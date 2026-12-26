# bvm

A terminal editor in Rust, built on ratatui, with tree-sitter highlighting,
a language server client, TOML config and themes, and a small dependency tree.

## Features

- **Vim motions:** operators × motions × text objects, counts, registers, `.`, macros,
  marks, Visual modes, search, ex commands with ranges and `:s`. Checked by over 600 golden
  tests, each with the text and cursor its keys must give.
- **Highlighting:** tree-sitter grammars loaded at runtime, one syntax tree per buffer
  updated incrementally on each edit, the visible lines highlighted with the grammar's
  own queries, injections included (code blocks in Markdown, Rust macro bodies).
- **Config:** `~/.config/bvm/config.toml` for theme, options, key bindings and the
  languages to install; `languages.toml` for per-language settings and extra grammars.
  Saving either while bvm runs reloads it.
- **Themes:** TOML files with a palette, UI keys and tree-sitter capture names.
  Built in: `default` (grey blue-purple, true colour) and `terminal` (the terminal's 16 colours).
- **Language servers:** set up per language in `languages.toml`, started for the
  first file of a project, on plain threads (no async runtime). Diagnostics with
  signs, underlines and counts, and a list of the project's problems (`diagnostic.list`);
  go to a symbol of the file or the project by name;
  go to definition, declaration, type definition and implementation; hover; completion
  as you type with a docs pane (LSP, file paths and words in the file); formatting
  through the language's formatter or the server; references, rename, code actions
  and signature help. Positions are negotiated as UTF-8, falling back to UTF-16.
- **File tree:** the current folder, in the control panel. Hidden until asked for,
  and only read then: bind `filetree.toggle` (open it and move in, or hide it) or
  `filetree.focus` (open it if needed and move in). While it is shown,
  `window.left` and `window.right` move between it and the file, going around at
  either edge; they never open it. In the tree, `j`/`k`,
  `gg`/`G` and `Ctrl-d`/`Ctrl-u` move, Enter opens a folder or a file, `J`, `-` or
  Enter on `../` goes up a level, `R` reads the folder again, and Esc or `q` hides
  it.
  `a` makes a file, or a folder when the name ends in `/`; `r` renames or moves; `d` moves to
  the Trash, after asking. `:Explore` has them too. Nothing is overwritten. Open files follow a
  rename with their unsaved changes and undo history, but text that names the file elsewhere,
  such as imports, stays as it is. As commands they are `:New NAME` and `:Rename OLD NEW`, from the
  listed folder, with `\` before a space in a name for `:Rename`. On Linux the Trash needs `gio`.
- **Control panel and dock:** the panel is a column that shows one view at a time: the
  file tree, the search, the Git page, the plugins page, the theme page, the sessions or a page of a plugin. `panelside` puts it on the `right` (the default) or
  `left`, and `filetreewidth` sets its width. The dock is a strip with an icon for each view, off
  until `:set dock` or `dock.toggle`; `dockside` puts it on the `left`, `right`, `top`
  or `bottom`. With the mouse, click an icon to show or hide its view, drag the dock to
  another edge, drag the panel's title row to the other side, or drag the line beside
  it to resize it. bvm keeps what was dragged in `~/.local/state/bvm/positions`, until
  that option changes in config.toml.
- **Search:** `search.toggle` (`<leader>fs`, or `Ctrl-T` in the mouse style) opens it in
  the control panel, with the selected text as the query if there is any. Type, and every
  place the project has that text appears, grouped by file; the text is taken as typed,
  and a capital makes case count. The arrows (or `Ctrl-j` and `Ctrl-k`) move, Enter opens
  a result, Tab folds a file, Esc goes back to the text and leaves the results up. A click
  opens a result or folds a file. `search.next_result` and `search.prev_result`
  (`<leader>fn` and `<leader>fp`, or `F4` and `Shift-F4`) go through them from the text.
  Saving a file searches again. It uses `rg`, or `grep -r` without it, and stops after 5
  seconds or 2000 results.
- **Terminal:** `Cmd-J`, `terminal.toggle` or `:terminal` opens your shell (`$SHELL`) in a
  pane below the code, or moves into it when it is open. `Cmd-J` in the pane hides it, and
  the shell keeps running. `Cmd-Up` goes back to the code and leaves the pane open,
  and `window.down` from the lowest window goes in. `Shift-Cmd-K` makes it taller and
  `Shift-Cmd-J` shorter, as `terminal.taller` and `terminal.shorter` do from keys of your
  own; bvm remembers the height, and `terminalheight` sets it in config.toml. Every other key is the shell's, Esc
  and `Ctrl-c` included. The wheel, or Shift with PageUp and PageDown, scrolls back
  through 10,000 rows, and dragging the title row changes the height too. Drag to select,
  double click for a word or path, triple for a line; `Ctrl-c` then copies it, and with
  nothing selected interrupts as always. `exit` closes the pane. Quitting or restarting bvm ends the shell and what runs in it, so bvm asks first
  while a command is running there; `:q!` doesn't ask. Jobs sent to the background with
  `&` don't count.
  `:terminal make` runs a command in the pane, in bvm's folder. The shell there goes on
  underneath and is back when the command ends. What the command printed stays until
  `Enter`; a full-screen program that ends well closes by itself.
  Where the terminal can't report Cmd, the key is `Ctrl-\` instead. macOS and
  Linux only.
- **Agent:** `Cmd-Option-B`, `agent.toggle`, `:agent` or the dock's `A` opens a pane beside
  the code for an AI agent. It is a plain shell, and starts nothing by itself; to have it
  run your agent's command, set `agent_command` in config.toml. It is always across from the control panel, so on the left unless `panelside`
  is `left`. It works as the terminal does: the key hides it from inside and the agent
  goes on, `Cmd-Up` or Cmd with the arrow towards the code goes back, `Shift-Cmd-K` and
  `Shift-Cmd-J` make it wider and narrower while it has the keys (`agent.wider`,
  `agent.narrower`, `agentwidth`). `Shift-Cmd-H` and `Shift-Cmd-L` move the line beside it
  left and right from anywhere, the code included, and so does dragging that line. So do
  `window.resize`, `window.resize_left` and `window.resize_right` from a window with no other
  beside it. Dragging the title row to the other side moves the agent there, and the control
  panel across from it. Dragging needs `mouse = true`.
  `Shift-Enter` is a new line in the prompt. The pane closes when its shell or command ends, and
  quitting bvm ends what runs in it, asking first as for the terminal.
- **Choosing a theme:** `:Themes`, `theme.pick`, `t` on the theme page or a click on that
  page's title lists every theme: those that come with bvm, those in `~/.config/bvm/themes/`
  and those of your plugins. The choice is written to `theme` in
  config.toml, the one bvm starts with; nothing else there changes. `:colorscheme <name>`
  only tries one, until bvm quits or reads config.toml again.
- **Theme page:** `:Theme`, `theme.toggle` (`<leader>T`) or the dock's `#` opens the theme
  in use for changing. Every value is there: the palette, then each editor and
  syntax key, which Enter or a click folds out into its text and background colours and
  bold, italic and the rest. On a colour, Enter or a click and then six hex digits change
  it, live from the sixth; Enter keeps it, Esc puts the old one back, and nothing at all
  (`Ctrl-u`, Enter) takes the colour out. A palette colour changes everything that uses
  it. `u` undoes, Esc goes back to the text with the page still up, `q` closes it.

  Until you save, only the file that was current when the page opened shows the changes,
  and closing the page or choosing another theme drops them. `s` (`:Theme_Save`,
  `theme.save`) saves the theme in place. `c` (`:Theme_Copy NAME`, `theme.copy`) goes on
  with a copy under a new name, which has no file until it is saved;
  `:Theme_Save NAME` does both. All are saved to `~/.config/bvm/themes/`, with a file's
  comments kept, and the saved theme becomes `theme` in config.toml. Saving one of bvm's own or a plugin's in place makes a file there that is
  used instead; delete the file to have the original back.
- **Sessions page:** `:Session`, `sessions.toggle` (`<leader>S`) or the dock's `S` lists the
  folder's sessions, `+` marking those with unsaved changes. `j` and `k` move, Enter or a
  double click goes to one and leaves the page up, `n` makes one, `d` deletes one after
  asking, `R` reads the list again, and Esc or `q` hides it. See Sessions under Configuration.
- **Git page:** `:Git`, `git.toggle` (`<leader>G`) or the dock's `G` shows the branch, the
  changed files, staged ones first, and the last commits. `j` and `k` move, Enter or a double
  click opens a file beside its last commit, `R` looks again, and Esc or `q` hides it. On a
  commit they fold out the files it changed, and the main area shows all its changes, file
  after file. Moving to one of the files shows only that one, and back on the commit all of
  them again. `l`, or Enter on a file, goes into the main area to scroll there, and Enter
  on the commit folds it again. The file tree and `:Explore`
  colour changed files and put a letter beside them: `M` modified, `A` added, `D` deleted,
  `R` renamed, `U` in conflict, `?` not in git yet. A folder with changes inside has a `•`.
  On the page, `a` or a click on `+` or `-` stages or unstages a file, or all of them on a
  section's title. `d` discards the changes in a file that aren't staged, and `c` opens
  `:Commit ` for a message. What is staged is the file as saved, without unsaved changes.
  `A` opens `:Amend ` with the last commit's title: Enter adds what is staged to that commit,
  under the title as you leave it. `s` opens `:Stash ` for a message, which may stay empty, and
  puts the changes away; new files stay unless they are staged. `git stash pop` brings them back.
  `S` on a commit makes one of it and all newer ones, with all their messages, after asking. It
  runs no hooks, leaves what is staged alone, and refuses when there is a merge among them.
  `r` on a commit opens `:Rewrite ` with its id and title, to change the title; the rest of its
  message stays. Newer commits get new ids too, and it refuses as `S` does for a merge.
  `P` pushes the branch to the one it follows, or as a new one to `origin`, after asking. It
  never forces. `p` pulls, only when that needs no merge or rebase; do those in the terminal.
  Neither can ask for a password, so they need a key or login that is already set up.
  `d` asks first, as there is no undo for it. A commit runs the repository's hooks as usual.
  This needs `git`. bvm runs it only while the page, a listing or a comparison is open, changes
  nothing but for these keys, and asks first when a repository's own settings would run other programs.
- **Side by side:** `:Diff` or `diff.toggle` (`<leader>D`) shows the file as it was in the last
  commit on the left of the file as it is now, as Enter on the Git page does. The two line
  up and scroll together, with `╱` where one side has no line. The right side is the file
  itself: edit it as always, and it is compared again as you type. `>` and `<`
  (`diff.next` and `diff.prev`) go to the next and previous change. While a comparison is
  open they do that in place of indenting, which `>` and `<` still do in Visual mode. The bar
  under both sides has the same two to click, and a line with a mark for each change: click a
  mark to go to it, or anywhere else on the line to go to that place. Also, `diff.put_back` (`<leader>cu`) makes
  the one at the cursor read as it did, which `u` undoes. A new commit updates the left side.
  Text that isn't UTF-8, or that git keeps in another form, can't be compared. `:Diff` again or a click on the `×`
  closes it. A deleted file, or a file of a commit, shows two old versions: `j`, `k` and the
  wheel scroll, `>` and `<` go between changes, from the page's list too, as do `n` and `N`, and Esc or `q` goes back to the page. The
  page makes way when both don't fit. The colours are `diff.added`, `diff.changed`,
  `diff.removed` and `diff.filler`.
- **Copy and paste:** pasting from the terminal works in every mode: at the cursor in
  Normal mode, in place of the selection in Visual mode, into the query of a picker.
  `Ctrl-c` in Visual mode copies to the system clipboard whatever `clipboard` says.
  `clipboard.copy`, `clipboard.cut` and `clipboard.paste` do the same from a key.
- **Keymap helper:** after the leader key, a panel lists the keys that can come next
  and what each does: its `name` from config.toml, or else its action, and `+` for
  a key that starts more bindings. It waits for the next key; Backspace takes one
  back and Esc cancels. `?` lists the keys of the file tree, `:Explore`, the comparison of
  two old versions or a page of the control panel in the same place: `?`, `q` or Esc closes
  the list, `j` and `k` scroll it when it doesn't fit, and any other key closes it and does
  what it always does. In a file `?` still searches backward, and in the control panel's
  search and the terminal it is typed.
- **`:Explore` (`:E`, `:Ex`):** lists the current file's folder (or one given) in the
  main area, with the same keys; `q` goes back to the file.
  `bvm <folder>` starts there.
- **Files:** opening another file keeps the current one in the background, changes
  and undo included (the `hidden` option, on by default). `Ctrl-o` and `Ctrl-i` walk the
  jump list across files; `:wa` writes every changed file it can, and names those it couldn't.
  `:1,5w part.txt` writes only those lines, as a copy (`!` to replace a file).
- **Files changed elsewhere:** when another program changes an open file, bvm reads it
  again, as a change `u` takes back. A file with unsaved changes is left alone, with
  a warning. `:set noautoread` turns this off.
- **Read-only files:** `:w` refuses one, and `:w!` overwrites it.
- **Files that are open:** `:w! NAME` over one closes its old tab, and refuses while that has unsaved changes.
- **Hard searches:** a pattern such as `\(a\+\)\+b` can take too long on a very long line. The search
  then stops with an error, and `:s` changes nothing.
- **Long lines:** Markdown and `.txt` files wrap them between words, and the other files scroll
  sideways. `:set wrap` and `:set nowrap` are for the file you are in; `wrap = true` or `false` in
  config.toml is for all of them. `gj` and `gk` move by rows on screen, while `j` and `k` still move by
  lines. In the mouse style the arrows, Home and End go by rows. Scrolling counts rows too, so a
  line taller than the window can be read. The side-by-side view doesn't wrap.
- **Brackets and quotes:** typing `(`, `[`, `{` or a quote types the closing one too, in both
  styles. Typing the closing one yourself steps over it, and Backspace in an empty pair takes
  both. With text selected in the mouse style, it goes around that. `autopairs = false` in config.toml, or
  `:set noautopairs`, turns this off.
  - `ys` with a motion or text object and a char puts that around the text: `ysiw)`, `ys$"`.
    `yss)` is for the line, and `S)` in Visual mode for the selection.
  - `cs"'` changes the quotes around the cursor, and `ds"` deletes them; the same for brackets.
  - `(`, `[` and `{` have a space inside, `)`, `]` and `}` don't, and `b` and `B` are `)` and `}`.
    `t` or `<` is a tag: type its name, then Enter or `>`; `dst` and `cst` are for the tag around.
- **Comments:** `gc` with a motion or in Visual mode, and `gcc`, comment lines or
  uncomment them. `comment` in languages.toml sets a language's marks.
- **Finders:** `find.files` lists the folder's files (with `rg --files`, so
  `.gitignore` applies; else a plain walk that skips hidden and build folders): type to filter,
  Tab marks several, Enter opens them. `find.buffers` is `:ls` filtered as you type.
  `find.grep` searches the folder's text as you type (the text as typed, not a
  regex; case ignored unless it has a capital) and opens the hit where it matched;
  `Ctrl-o` comes back. It uses `rg`, or `grep -r` when rg isn't installed (which
  doesn't read `.gitignore`, but skips `.git`, `target` and `node_modules`), and stops
  after 5 seconds or 2000 hits. On screens 120
  columns wide, a pane shows the highlighted file.
- **Buffer list:** each file gets a number when first opened. `:ls` opens a picker of
  the open files on the one shown before; `:b` takes a number or part of a name;
  `:bn` and `:bp` step through them; `:bd` closes one (`!` drops its changes).
  Text without a file name is in the list as `[No Name]`, and keeps its number when `:w NAME`
  gives it one.
  Actions `buffer.list`, `buffer.next`, `buffer.prev` and `buffer.delete` bind them.
- **Whole frames:** when the terminal supports synchronized output, it shows each
  frame at once, never half drawn. bvm asks it at startup; `:set termsync=no` turns
  this off and `termsync=yes` skips the check. `bvm health` shows the answer.
- **Buffer row:** with two or more files open, a row at the top shows them, `+` marking
  unsaved ones. `buffer.1` to `buffer.9` (`<leader>b1` and so on) go to one by its
  place in the row, `buffer.next` and `buffer.prev` step through them, and
  `buffer.delete` (`<leader>bd`, or `:bd`) closes the current one.
  `:set showtabline=0` hides the row and `2` always shows it.
- **Splits:** `:vsplit` and `:split` (with a file, if you like) open a window to the
  right or below, as many as fit. `window.left`, `right`, `up` and `down` move between
  them and around the edges; the control panel comes after the last. `Ctrl` with
  `h` `j` `k` `l` does this by default, out of the terminal and agent panes too; with nothing
  that way, the key goes to the program in the pane. `:close` closes one
  and `:only` the others; their files stay open. `:q` closes the window while there
  are several. `lsp.definition_beside` opens the definition in the other window and
  leaves the cursor where it is. Two windows on one file share it, edits and all.
  `window.resize` lets `h j k l` or the arrows move the window's right or bottom border
  (the left or top one for the last window) until Esc; `=` or `window.equal` evens the
  sizes out. `window.resize_left`, `right`, `up` and `down` do one step.
- **Mouse:** off until `:set mouse` (or `mouse = true` in config.toml). A click moves the
  cursor, to another split too; dragging selects in Visual mode, a double click a word
  and a triple click a line. The wheel scrolls what is under the pointer without moving
  there. Files in the buffer row switch with a click; in the file tree and pickers a click
  selects and a double click opens. Drag the line between two splits, or the name row
  between one and the one below, to resize them. Macros and `.` ignore the mouse. While
  it is on, the terminal's own selection needs a key held: Shift in most terminals.
- **Mouse editing style:** `editorstyle` (`editorStyle` works too) is `keyboard`, Vim's
  modes and keys, or `mouse`, where typing always inserts and there is no Normal mode.
  It has the mouse on whatever `mouse` says, and switches at once with
  `:set editorstyle=...`. In it:
  - *Selecting:* Shift with a movement, or dragging; typing or pasting replaces it.
    `Ctrl` or `Alt` with the left and right arrows moves by the word, `Ctrl-A` selects all.
  - *Editing:* `Ctrl-C`, `Ctrl-X` and `Ctrl-V` (the whole line when nothing is selected),
    `Ctrl-Z` and `Ctrl-Y`, `Ctrl-/` for comments, `Tab` and `Shift-Tab` to indent the
    selected lines, `Alt-Up` and `Alt-Down` to move them, `Alt-Backspace` to delete a word.
  - *Files:* `Ctrl-S` saves, `Ctrl-P` finds a file, `Ctrl-B` shows the file tree,
    `Ctrl-PageUp` and `Ctrl-PageDown` change buffer, `Ctrl-W` closes, `Ctrl-Q` quits.
    The last two ask what to do with unsaved changes.
  - *Finding:* `Ctrl-F`, then `F3` or `Ctrl-G` and `Shift-F3`. The pattern is Vim's kind.
  - *Code:* `F12` definition, `Shift-F12` references, `F2` rename, `F8` next problem,
    `Ctrl-K` docs, `Ctrl-O` back.
  - `Ctrl-E` opens the `:` command line, for everything else.
  - Resting the pointer on a problem or its sign shows it. A right click (or
    `Shift-F10`) opens a menu. The wheel leaves the cursor where it is.

  In both styles `Ctrl`-click or `Alt`-click goes to a definition; terminals don't
  report Cmd with a click. Bindings for the mouse style go in `[keys.mouse]`.
- **Several cursors:** each key happens at every cursor, in both styles: typing, deleting,
  commands, selections, completion, copy and paste.
  - *Adding:* `<leader>ca` and `<leader>cb` (or `Cmd-Alt-Up` and `Cmd-Alt-Down`) add one on
    the line above or below. `<leader>cd` selects the word, then adds one at its next match
    each time; `<leader>cD` adds one at every match. With part of a line selected, they look
    for that. `<leader>cl` puts one on each selected line. `Ctrl-Alt`-click adds one.
  - *Caret mode*, for moving and removing one: `<leader>c.` and `<leader>c,` start it with
    the next or previous one picked. Movement keys, or a click, then move only that one; `.` and `,` pick another, `x`
    removes it, and `Esc` is done. Any other command ends it too, and happens at all.
    `<leader>cx`, or `Ctrl-Alt`-click on one, removes it right away. Meanwhile the status
    line has `CARET` in another colour, and the other cursors are fainter.
  - *Undoing that:* `<leader>cz`, or `u` in Caret mode, takes back the last cursor
    added, moved by itself or removed, and also an `Esc` that dropped them all. The text
    stays as it is; an edit starts this afresh. In the mouse style `Ctrl-Z` or `Cmd-Z` does
    it too, when the cursors changed after the last edit.
  - *The bar:* with the mouse on, and always in the mouse style, a row under the text has
    how many there are and `< prev`, `next >`, `undo` and `clear` to click. `< prev` and
    `next >` start Caret mode, where it also has `remove` and `done`.
  - `Esc` goes back to one cursor; in Insert or Visual mode it first leaves that at all.
  - A change at all of them is one undo step, and undo puts the cursors back. Each pastes
    what it copied itself.
  - `:` commands run once, and cursors that meet become one. The bar has their
    number, or without it the status line.

  The mouse style has `Cmd-D`, `Shift-Cmd-D` and `Cmd-L` for the matches and lines, and
  `Cmd-.` and `Cmd-,` for Caret mode. The `<leader>` keys come from the default config; a config
  made before needs its `cursor.*` lines. A theme can set `"cursor.other"`.
- **Cmd keys (macOS):** in both styles `Cmd-S` saves, `Cmd-Z` and `Shift-Cmd-Z` undo and
  redo, `Cmd-X` cuts and `Cmd-V` pastes. The mouse style also takes Cmd for its other
  letters, and with the arrows for the ends of the line and the file. This needs a
  terminal with the kitty keyboard protocol (WezTerm: `enable_kitty_keyboard = true`),
  and not a key the terminal uses itself: WezTerm keeps `Cmd-C`, `F`, `K`,
  `Q` and `W` unless its config gives them up.
- **Undo:** tree with `u` and `Ctrl-r`, saved on every write, so undo survives a restart.
- **Scrolling and numbers:** `zt` `zz` `zb` (and `z<CR>` `z.` `z-`) put the cursor's
  line at the top, middle or bottom; `Ctrl-e` and `Ctrl-y` scroll a line at a time.
  `Ctrl-a` and `Ctrl-x` add to and subtract from the number at or after the cursor
  (decimal, `0x` hex, `0b` binary), on each selected line in Visual mode, and with
  `g Ctrl-a` by a growing amount per line.
- **Command line:** Up and Down recall earlier commands that start with what is
  typed (Ctrl-p and Ctrl-n recall any); `:` commands and searches have separate
  histories, kept between sessions. Tab and Shift-Tab complete command names, files
  for `:e` and `:w`, folders for `:E`, options for `:set` and themes for
  `:colorscheme`, with the choices listed in place of the status line.
- **`gn` / `gN`:** select the next (previous) match of the last search, or use it
  with an operator: `cgn` then `.` changes the matches one at a time.
- **`:s///c`:** asks about each match: `y` `n` `a` (all the rest) `l` (this one, then
  stop) `q`, `Ctrl-e` / `Ctrl-y` to scroll. All of it is one undo step.
- **`:g` / `:v` / `:norm`:** `:g/pat/cmd` runs an ex command on every matching line
  (`:g!` and `:v` on the others), skipping lines deleted on the way; `:norm keys`
  types Normal-mode keys on each line of a range (`:norm!` ignores key bindings).
  Each is one undo step.
- **Live `:s` preview:** while a `:s` is typed, the document shows its result with
  each replacement marked (the theme's `substitute` style); with only the pattern
  typed so far, its matches are marked. Esc takes it all back, and Enter does exactly
  what the preview showed, as one undo step. Nothing reaches a language server until
  Enter. `:set nosubpreview` turns it off.

Differences from Vim, on purpose: `Y` is `y$`, 'startofline' is off,
`S` in Visual mode puts something around the text (`C` and `R` change whole lines), `=` copies the indent of the line above, and `gq` wraps at 'textwidth'.

## Getting started

```sh
cargo install --path . --locked
bvm path/to/file        # the first start writes ~/.config/bvm/config.toml
```

Optional: [ripgrep](https://github.com/BurntSushi/ripgrep) (`rg`), for searching a folder and
listing its files. Without it bvm searches with `grep -r` and lists the files itself, neither of
which reads `.gitignore`.

The first time bvm starts without a `config.toml`, it writes its default one there:
leader on Space, finders under `<leader>f`, language server keys under `<leader>e`,
and a comment on each setting. If a config.toml is already there, a file or a
symlink, bvm leaves it alone, and it never writes to the file again. `bvm config
default` prints the version this bvm ships with, to compare against yours;
`bvm config init` writes it if it's missing.

Syntax colours are opt in: list languages in config.toml's `languages`, then run
`bvm grammar sync`.

`grammar sync` needs `git` and a C compiler (`cc`, or `$CC`). It fetches each grammar
over HTTPS at the commit pinned in [runtime/grammars.toml](runtime/grammars.toml) (git
checks every file against that commit's hash, so what's built is what was pinned), compiles
it into `~/.config/bvm/grammars/`, copies its queries to `~/.config/bvm/queries/`, and
removes grammars no longer listed. It checks that each grammar loads and its queries
compile before replacing an installed one. If config.toml or languages.toml can't be
read, or the `languages` list has a mistake, it says so and changes nothing.

| Command | What it does |
| --- | --- |
| `bvm grammar list` | Every language bvm knows, and which are installed |
| `bvm grammar sync` | Install exactly the languages in config.toml |
| `bvm grammar build <lang>` | Rebuild one grammar |
| `bvm health` | Config problems, synchronized output, grammar status, and whether each language server runs |
| `bvm config default` | Print the default config.toml |
| `bvm config init` | Write the default config.toml if there is none |

## Configuration

All configuration lives in `$XDG_CONFIG_HOME/bvm` (default `~/.config/bvm`).
The default config.toml is [runtime/config.toml](runtime/config.toml);
[examples/config](examples/config) has a commented languages.toml.

**config.toml**

| Key | Meaning |
| --- | --- |
| `theme` | A file in `themes/`, or the name of a built-in theme or a plugin's |
| `languages` | Grammars `bvm grammar sync` installs |
| `[options]` | Any `:set` option; underscores are allowed (`relative_number = true`) |
| `[keys]` `leader` | The `<leader>` key, such as `"space"` |
| `[keys.normal]`, `[keys.visual]`, `[keys.insert]`, `[keys.mouse]` | Key bindings, below |
| `[keys.global]`, `[keys.panes]` | Keys that work everywhere, and in the terminal and agent panes only |

A key binding maps keys, written like `gd`, `<C-s>` or `<leader>w`, to one of:

- an action name: `"<leader>ed" = "lsp.definition"` (see `ACTIONS` in [src/keymap.rs](src/keymap.rs))
- an ex command: `"<leader>w" = ":w"`
- keys, not remapped: `Q = { keys = "gqap" }`
- a program in the terminal pane: `"<leader>r" = ":terminal make run"`
- a shell command with no screen: `"<leader>m" = { run = "make", in = "background" }`; both
  run in bvm's folder

Any of these can carry a `name`, which the keymap helper shows in place of the
action: `"<leader>t" = { do = "filetree.toggle", name = "File tree" }`, where `do`
takes an action name or `:command`. `name` also goes on `keys` and `run` tables.
A table with only a name labels the bindings under those keys:
`"<leader>e" = { name = "LSP" }` shows `e → +LSP`.

`[keys.global]` and `[keys.panes]` take one key each, with Cmd, Ctrl or Alt, or an F key:
`"<Cmd-j>"`, `"<C-t>"`, `"<Cmd-S-k>"`. Giving an action another key takes it off its
built-in one, and `"none"` turns a key off. The built-in ones, such as `Cmd-J`, are listed
in the default config (`bvm config default`).

**Sessions.** `bvm` without a file opens what was open in that folder last time: the files
with their cursors, the splits, the control panel's page and unsaved changes. Programs in
the panes are not started again.

| | |
| --- | --- |
| `bvm` | The folder's last session; a new one if another bvm has that open. In a repository, one without a name is called after the repository's folder, unless another session here is |
| `bvm --new [NAME]` | A new session; the others stay |
| `bvm --session [NAME]` | The session with that name, or a list to choose from |
| `:Session NAME` | Go to the session with that name, made if there is none |
| `:Session` | The sessions page in the control panel |
| `:Session_Delete NAME` | Delete it, but none of your files; `!` if it has unsaved changes. From the one you are in, bvm goes on to the last used |
| `:session` | The list in a picker: `Enter` opens one, and the one you leave keeps its unsaved changes |
| `:session new [NAME]`, `:session name NAME`, `:session NAME` | Start one, name this one, open one |

Unsaved changes are copied every few seconds to `~/.local/state/bvm/sessions`, which only
you can read, so a crash or a closed window costs a moment's typing. They come back as
unsaved changes: `u` shows the file as it is on disk, and `:w` still refuses to replace what
another program wrote since. Dropping changes on purpose (`:q!`, "Don't save") drops the copy.
`:wqa` and `:xa` stop at text without a file name; `:wqa!` quits, and the session keeps that text.
Texts over 64 MB are not copied. `bvm FILE` leaves the folder's session alone, but its
unsaved changes are kept too, and come back with the same `bvm FILE`. The last 20 sessions of a
folder are kept, besides those with a name or unsaved changes. `session = false` under
`[options]` turns all of this off, though `:restart` still opens the same files.

Bindings apply at the start of a command in Normal mode. One that is
also the start of a longer binding waits 'timeoutlen' ms for the next key.

More options: `cursorline`, `smartindent` (indent after `{ ( [`, outdent
a typed closing bracket), `timeoutlen`, `undofile`, and `clipboard` (`unnamedplus` makes
yanks and puts use the system clipboard; `osc52` copies through the terminal).
`:Themes` chooses the theme and sets it here; `:colorscheme <name>` tries one while running.

**Language servers.** A `[[language]]` entry in languages.toml names its server and
formatter. bvm never downloads servers: they come from PATH, or from the folders in
config.toml's `tool_path`, which are searched first.

```toml
[[language]]
name = "lua"
server = { command = "lua-language-server", config = { Lua = { diagnostics = { disable = ["lowercase-global"] } } } }
formatter = { command = "stylua", args = ["--stdin-filepath", "{file}", "-"] }
format_on_save = true
```

| Action | Does |
| --- | --- |
| `lsp.definition`, `lsp.declaration` | Jump; several results open a list |
| `lsp.hover` | Docs for what's under the cursor; `Ctrl-d`/`Ctrl-u` scroll, Esc closes |
| `lsp.definition_beside` | The definition in another window, made when there is only one |
| `lsp.type_definition`, `lsp.implementation` | Go there; a list when there are several |
| `diagnostic.list` | Problems in every file the servers reported on, open or not, errors first; type to filter |
| `lsp.references`, `lsp.code_action` | A list: `j`/`k`, Enter, Esc |
| `lsp.symbols` (`<leader>es`) | The file's functions, types and so on; type to filter, Enter goes there |
| `lsp.project_symbols` (`<leader>eS`) | The same for the project, asking the server as you type |
| `lsp.rename` | Opens `:rename <word>` to edit |
| `lsp.format` | The formatter command, else the server's formatting |
| `lsp.signature_help` | Also shown by itself after `(` and `,` |
| `diagnostic.next`, `diagnostic.prev`, `diagnostic.float` | Move between problems; show the line's |

In Insert mode, completion keys: Tab and
Shift-Tab move, Enter accepts, Ctrl-e hides, Ctrl-Space shows (or toggles the docs).
`:set noautocomplete` turns the menu off until Ctrl-Space. `:lsp` lists servers;
`:lsp restart` and `:lsp stop` do what they say. Server stderr goes to
`~/.local/state/bvm/lsp/<language>.log`; `BVM_LSP_TRACE=<file>` logs every message.

**Themes** (`themes/<name>.toml`):

```toml
[palette]
night = "#1e1e2e"
violet = "#b48ead"
green = "#8fbf7f"

[ui]
background = "night"
"statusline.insert" = { bg = "green", fg = "night", bold = true }

[syntax]
keyword = { fg = "violet", bold = true }
"keyword.function" = "violet"   # falls back to keyword when unset
```

Syntax keys are tree-sitter capture names; older names some grammars still use
(`text.title`, `field`, `method`) map to current ones (`markup.heading`,
`variable.member`, `function.method`). UI keys are listed in
[runtime/themes/default.toml](runtime/themes/default.toml).

## Plugins

Three plugins come with bvm and need no building: `trim` (strips trailing spaces),
`changes` (marks lines changed since the last save) and `indent` (`ii`/`ai` select
an indented block, `]i`/`[i` move out of it). List them in `plugins` to turn them on.

`:Plugins`, `plugins.toggle` (`<leader>P`) or the dock's `+` opens a page in the control
panel with every plugin you have: those in effect, those that don't work and why (a
crash, settings the plugin won't take, not built in), and those that are off. `j`/`k` or
the arrows move, Enter or a click shows what a plugin adds and its settings, Esc or `q`
closes it. It only shows them: `plugins` in config.toml decides, and saving that file
updates the page. A plugin's `about` is its line there.

Other plugins are Rust library crates in `~/.config/bvm/plugins/<name>/`, compiled
into bvm by `bvm plugin sync`. They depend on `bvm-api`, never on bvm itself:

```toml
# ~/.config/bvm/plugins/mine/Cargo.toml
[dependencies]
bvm-api = { git = "https://github.com/Alexander-Brandon/bvm" }
```

```toml
# ~/.config/bvm/config.toml
plugins = ["trim", "mine"]

[plugin.trim]            # passed to the plugin when it starts
on_save = true

[build]
lto = "off"              # "off" (default, fastest rebuilds), "thin" or "fat"
# source = "~/src/bvm"   # bvm's source, if not where this binary was built

[keys.normal]
"<leader>ft" = "trim.buffer"
```

```sh
bvm plugin sync     # build bvm with your listed plugins, check the config, install
                    # (lists crates new since the last sync and asks first; --yes skips)
bvm plugin list     # which plugins this binary includes
bvm plugin check    # config problems, as this binary sees them
```

Sync builds in `~/.cache/bvm/`, runs the new binary's `plugin check`, and only then
replaces the running binary. A running bvm then says so; `:restart` loads it. Unsaved changes
come along as unsaved changes. When no copy of them can be kept, as with sessions turned off,
it says so and stays open; `:wa` saves them and `:restart!` goes on without them.
A plugin that panics is stopped, its half-made edit undone, and the panic logged
in `~/.local/state/bvm/plugins/<name>.log`. Plugins are trusted code with your
permissions; there is no sandbox.
Plugins can show a popup (`h.popup`) and open a picker (`h.picker`), the list LSP
menus and `:ls` use; the choice comes back through `Plugin::picker`. A picker can
filter as you type (`Filter::Fuzzy`), or pass each query to the plugin and show
what it sends back (`Filter::Live`, for things like grep); with `multi`, Tab marks
items; with `preview`, a pane beside the list shows each item's file or text when
the screen is 120 columns wide.

Plugins can also draw over a file without changing it: signs beside lines
(`h.set_signs`), highlighted spans (`h.set_highlights`), and text after a line's
end that isn't in the file (`h.set_virtual_text`), each styled by a theme key.
Each call replaces that plugin's list for the current file. bvm moves them with
edits, drops them with their line, and keeps them with their file in the background.
The sign column is always shown, so text never shifts sideways (`:set signcolumn=no`
hides it); two signs on one line sit side by side, a diagnostic's first.

Plugins can add motions (`motions: &["]a"]`, answered by `Plugin::motion`) and
text objects (`objects: &['a']` gives `ia` and `aa`, answered by `Plugin::object`), have a
page in the control panel (`page`, answered by `Plugin::page` and `Plugin::page_key`, with `Plugin::page_keys` for what `?` lists), and
take clicks beside lines (`gutter`, answered by `Plugin::gutter_click`). They can also run a
program in the terminal pane (`Host::terminal`), say something about the word under the
pointer (`Plugin::hover`), and keep things in the session (`Plugin::save` and `Plugin::load`).
They work like bvm's own: alone, after an operator (`d]a`, `cia`), in Visual mode,
with counts and with `.`. The plugin only says where the motion goes or what the
object covers, and can read the file but not change it while it answers. A plugin
may claim any keys, bvm's own included, and its claim wins; a key binding in
config.toml still wins in Normal mode, and between two plugins the one listed first
wins. Where a longer key could still follow (a plugin's `g` and bvm's `gg`), bvm
waits for the next key with no timeout: Enter runs the shorter one, and a key
that continues nothing runs it and then itself. `bvm plugin check` and `bvm health` warn about each
overlap.

A plugin can bring themes, which are there to choose while it is on. One that has nothing
else needs only this:

```rust
pub static PLUGIN: PluginSpec = PluginSpec {
    name: "mine",
    about: "my themes",
    themes: &[("dawn", include_str!("dawn.toml"))],
    new: bvm_api::themes_only,
    ..PluginSpec::NONE
};
```

Every spec ends with `..PluginSpec::NONE`, so fields added to `PluginSpec` later
come with a default instead of breaking the plugin.

A plugin can go to a place in any file (`h.open`), draw in open files that aren't shown
(`h.decorate`) and read where its signs have moved to (`h.signs`). One that runs something
says so in `Plugin::busy`, and bvm asks before quitting ends it.

### The debugger

`debug` comes with bvm. It needs a debug adapter, a program that speaks the Debug Adapter
Protocol and controls yours, and a program built with debug information:

```toml
plugins = ["debug"]

[plugin.debug]
adapter = "my-adapter"           # its command, or a list with arguments
program = "target/debug/app"     # optional: what :Debug starts when you don't name one
args = []
launch = {}                      # more settings for the adapter's launch request
```

| Command | Action | |
| --- | --- | --- |
| `:DebugBreak` | `debug.breakpoint` | Set or remove a breakpoint on this line |
| `:Debug [PROGRAM ARGS]` | `debug.continue` | Start, or go on when stopped |
| `:DebugOver`, `:DebugInto`, `:DebugOut` | `debug.over`, `debug.into`, `debug.out` | Step |
| `:DebugBreak CONDITION` | | Set one that stops only when `CONDITION` is true, such as `n > 3`, or change it |
| `:DebugValue [EXPRESSION]` | `debug.value` | What a variable is: the one at the cursor, or what you type |
| `:DebugVars` | `debug.variables` | The variables here |
| `:DebugWhere` | `debug.where` | Back to the line it stopped at |
| `:DebugPage` | `debug.page` | The debugger's page in the control panel |
| `:DebugOutput` | `debug.output` | What the program printed |
| `:DebugPause`, `:DebugStop` | `debug.pause`, `debug.stop` | Stop it for now, or end it |

The page, also opened with the dock's `D`, has the variables, the call stack and the
breakpoints. Enter or a double click shows or hides a variable's parts, and goes to a
function or a breakpoint; choosing a function shows its variables. `d` removes the
breakpoint it is on. With the mouse on, a click on a line number or beside it sets or
removes a breakpoint while `debug` is in `plugins`.

In the mouse style, resting the pointer on a variable shows its value while the program is
stopped, in the file of the function that is shown.

A program that draws a screen or reads what you type needs a terminal. Adapters that can ask
for one have a setting for it, often `launch = { runInTerminal = true }`; the program then
runs in the terminal pane (`Cmd-J`), over the shell there. Enter closes it once it is over.

No keys are set; bind the actions you want. `●` is a breakpoint, `◆` one with a condition, `○` one the program has no
code for, and `▶` the line it stopped at. bvm doesn't build the program, but says when it
is older than the source. Nothing starts by itself, and nothing is read from the project
folder. The session keeps the breakpoints, but not those of `bvm FILE`.

Four plugins with tests: [trim](examples/plugins/trim/src/lib.rs) strips
trailing spaces, [changes](examples/plugins/changes/src/lib.rs) marks lines
changed since the file was opened or saved, and [indent](examples/plugins/indent/src/lib.rs)
adds a text object and two motions, and [debug](examples/plugins/debug/src/lib.rs) is
the debugger.

## Build and test

```sh
cargo test
GOLDEN=dw cargo test --test golden           # one golden case
FUZZ_ROUNDS=20000 cargo test --test fuzz     # longer random run
BVM_TEST_SHELL=/bin/dash cargo test --test shell   # the terminal pane with another shell
```

The syntax tests use tree-sitter-rust and tree-sitter-md as dev-dependencies, at the
revisions the registry pins, so they need no network and no installed grammars.

Undo history and global marks live in `$XDG_STATE_HOME/bvm` (default `~/.local/state/bvm`).

## Layout

| File | Role |
| --- | --- |
| `src/main.rs` | The stock binary: `bvm::run(&[])`, no plugins |
| `src/app.rs` | Terminal setup, subcommands, the main loop, config file watching |
| `src/picker.rs`, `src/fuzzy.rs` | Pickers: keys, filtering, previews; the fuzzy matcher |
| `src/file_ops.rs` | Making, renaming and deleting files |
| `src/finder.rs` | `find.files`, `find.buffers`, `find.grep` |
| `src/theme_view.rs` | The control panel's theme page |
| `src/theme_files.rs` | Choosing, copying and saving themes |
| `src/plugin_view.rs` | The control panel's plugins page |
| `src/plugins.rs` | Plugins built into the binary: calls, events, panics, the `Host` they see |
| `src/sync.rs` | `bvm plugin sync`, `list` and `check` |
| `crates/bvm-api/` | The plugin interface: `PluginSpec`, `Plugin`, `Host`, `testing::FakeHost` |
| `examples/plugins/trim/`, `examples/plugins/changes/`, `examples/plugins/indent/`, `examples/plugins/debug/` | The plugins that come with bvm |
| `src/decorations.rs` | Plugins' signs, highlights and virtual text, kept in step with edits |
| `src/editor.rs` | Editor state, key dispatch and bindings, Insert mode, command line, `.`, macros |
| `src/grammar.rs` | Parses Normal and Visual mode keys into commands |
| `src/ops.rs` | Motions, operators, Visual mode, put, join, search |
| `src/ex.rs` | Ex commands, ranges, `:s` |
| `src/motion.rs`, `src/textobj.rs` | Motions and text objects |
| `src/regex.rs` | Vim-dialect regex engine for `/` and `:s` |
| `src/registers.rs` | Registers, the system clipboard, OSC 52 |
| `src/keys.rs` | Keys as chars, and how they are written |
| `src/keymap.rs` | Key bindings from config.toml, named actions |
| `src/options.rs` | Options, `:set`, `[options]` |
| `src/termcaps.rs` | Asks the terminal at startup what it supports |
| `src/config.rs` | Loading the config folder |
| `src/languages.rs` | Grammar registry, languages.toml, detecting a file's language |
| `src/syntax.rs` | Loading grammars, incremental parsing, highlighting, injections |
| `src/install.rs` | `bvm grammar` and `bvm health` |
| `src/lsp.rs` | Language server processes, JSON-RPC framing, requests and replies |
| `src/ide.rs` | Language server features in the editor, popups, completion, line diff |
| `src/problems.rs` | Problems in every file, and their list |
| `src/windows.rs` | Splits: the layout, moving between windows, closing them |
| `src/search.rs` | The control panel's search |
| `src/shell.rs` | The terminal and agent panes: their keys, the program's output, scrolling back |
| `src/screen.rs` | What a program in the pane has drawn, from the terminal codes it prints |
| `src/pty.rs` | Starting a program in a terminal of its own, and ending it |
| `src/session.rs` | Sessions: saving, opening, deleting them |
| `src/session_view.rs` | The control panel's sessions page |
| `src/git.rs` | Running git and reading what it prints |
| `src/diff.rs` | Two versions of a file side by side |
| `src/git_view.rs` | The control panel's Git page |
| `src/page_view.rs` | The control panel's pages that belong to plugins |
| `src/wrap.rs` | Rows on screen: where long lines break, and what is on which row |
| `src/pairs.rs` | Closing brackets as they are typed, and `ys`, `cs`, `ds` |
| `src/panel.rs` | The control panel and the dock: where they go, positions kept from dragging |
| `src/gui.rs` | The mouse editing style: its keys, selection and clipboard |
| `src/cursors.rs` | More than one cursor: running each key for all of them |
| `src/pointer.rs` | Its problems beside the pointer, and the right-click menu |
| `src/mouse.rs` | Clicks, dragging and the wheel; asking the terminal for mouse events |
| `src/buffers.rs` | Files in the background, files changed on disk, the jump list, the buffer list |
| `src/theme.rs` | Theme files and capture-name fallback |
| `src/document.rs` | Rope, file load and save, marks, undo steps, edit log |
| `src/undo.rs` | Undo tree and its on-disk format |
| `src/ui.rs` | Drawing |
| `runtime/` | Grammar registry and built-in themes, compiled into the binary |
| `tests/golden.rs` | Golden tests: keys typed into a text, and the text and cursor they must give |
| `tests/syntax.rs` | Highlighting, injections, incremental parsing against fresh parses |
| `tests/editor.rs` | Files, persistent undo, global marks, config, key bindings |
| `tests/lsp.rs` | The client against `tests/fake_lsp.py`, a scripted server (needs python3) |
| `tests/theme.rs` | The theme page, choosing and saving themes |
| `tests/plugins.rs` | Plugins through the editor: commands, actions, events, panics, pickers |
| `tests/buffers.rs` | The buffer list |
| `tests/file_ops.rs` | Making, renaming and deleting files from the file tree |
| `tests/pairs.rs` | Brackets and quotes closed as they are typed |
| `tests/wrap.rs` | Long lines over several rows: drawing, moving, scrolling, clicking |
| `tests/finder.rs` | The finders; grep with both rg and grep |
| `tests/gui.rs` | The mouse editing style |
| `tests/search.rs` | The control panel's search |
| `tests/slow_search.rs` | Searches with an `rg` that prints nothing |
| `tests/clipboard.rs` | Pasting, `Ctrl-c`, the clipboard actions |
| `tests/decorations.rs` | Plugin decorations drawn, moved with edits, and kept per file |
| `tests/fuzz.rs` | Random key sequences, with highlighting and completion on, must not panic |
