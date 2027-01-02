//! Draws the editor: gutter and text, a status line, and the command line.
//! Every colour comes from the theme (see [`crate::theme`]).

use std::collections::BTreeMap;

use crate::api::RowKind;
use ratatui_core::buffer::Buffer;
use ratatui_core::layout::{Position, Rect};
use ratatui_core::style::{Color, Modifier, Style};
use ratatui_core::terminal::Frame;
use unicode_width::UnicodeWidthStr;

use crate::api::Filter;
use crate::buffers::Tab;
use crate::diff::{self, Kind, RowLine};
use crate::editor::{Editor, Mode, char_width};
use crate::explorer::{Explorer, Focus};
use crate::grammar::VisualKind;
use crate::ide::{PopupKind, StyledLine};
use crate::mouse::Spot;
use crate::ops::Region;
use crate::panel::{self, View};
use crate::pointer;
use crate::screen::Part;
use crate::search;
use crate::shell::{NO_ROOM, Pane, Shell};
use crate::syntax::Highlights;
use crate::theme::Theme;
use crate::wrap::Piece;

pub fn draw(frame: &mut Frame, ed: &mut Editor) {
    let area = frame.area();
    ed.check_diff();
    ed.mouse.clear_spots();
    ed.shell.visible = false;
    for tab in ed.agent.tabs_mut() {
        tab.visible = false;
    }
    if area.height < 3 || area.width < 8 {
        ed.lsp.trust.presented = false;
        return;
    }
    let mut text_area = Rect {
        height: area.height - 2,
        ..area
    };
    // The dock takes an edge and the control panel a side, while there is room.
    ed.mouse.screen = text_area;
    let dock_area = if ed.opts.dock {
        panel::split_dock(&ed.opts.dockside, &mut text_area)
    } else {
        None
    };
    ed.mouse.inside_dock = text_area;
    // Without the dock its pages are boxes over the code, as pickers are.
    let boxed = ed.settle_boxed_view();
    let view = ed.panel_view().filter(|_| ed.opts.dock);
    let panel_area = if view.is_some() {
        panel::split_panel(&ed.opts.panelside, ed.opts.filetreewidth, &mut text_area)
    } else {
        None
    };
    // Across from the panel is the agent.
    let agent_left = ed.agent_on_left();
    let agent_area = if ed.agent.shown {
        ed.agent.split_side(ed.opts.agentwidth, agent_left, &mut text_area)
    } else {
        None
    };
    // Open files along the top, beside the panel, while there is room.
    let wanted = ed.opts.showtabline;
    let mut tab_line = None;
    if wanted > 0 && area.height > 4 {
        let tabs = ed.tabs();
        if tabs.len() > 1 || wanted > 1 {
            let row = Rect { height: 1, ..text_area };
            tab_line = Some((row, tabs));
            text_area.y += 1;
            text_area.height -= 1;
        }
    }
    // The terminal goes under the code, beside the panel.
    let shell_area = if ed.shell.shown {
        ed.shell.split(ed.opts.terminalheight, &mut text_area)
    } else {
        None
    };
    let status_area = Rect {
        y: area.bottom() - 2,
        height: 1,
        ..area
    };
    let cmd_area = Rect {
        y: area.bottom() - 1,
        height: 1,
        ..area
    };

    let buf = frame.buffer_mut();
    buf.set_style(area, ed.theme.base);
    let current = ed.doc.path.as_deref().and_then(|p| p.canonicalize().ok());
    let mut list_cursor = None;
    if let Some(strip) = dock_area {
        draw_dock(buf, ed, strip);
    }
    let rule = if ed.opts.panelside == "left" {
        Rule::Right
    } else {
        Rule::Left
    };
    if let (Some(rect), Some(view)) = (panel_area, view) {
        list_cursor = draw_view(buf, ed, view, rect, rule, current.as_deref());
    }
    if let Some((row, tabs)) = &tab_line {
        for (i, rect) in draw_tabs(buf, &ed.theme, tabs, *row) {
            ed.mouse.add_spot(rect, Spot::Tab(i));
        }
    }
    // The windows; more than one have their file's name under them.
    let rects = ed.windows.arrange(text_area);
    let focused = ed.windows.focused();
    let mut pane = text_area;
    let mut gutter = 0;
    let mut cursor_bar = false;
    for (id, rect) in &rects {
        let mut inner = *rect;
        if rects.len() > 1 {
            inner.height -= 1;
            ed.mouse.add_spot(*rect, Spot::Name(*id));
        }
        if *id != focused {
            let drawn = ed.with_window(*id, |ed| {
                draw_window_name(buf, ed, *rect, false);
                if ed.diff_here() == Some(true) {
                    draw_versions(buf, ed, inner);
                    return None;
                }
                Some(draw_window(buf, ed, inner))
            });
            if let Some((gutter, inner)) = drawn.flatten() {
                ed.mouse.add_spot(inner, Spot::Text { window: *id, gutter });
            }
            continue;
        }
        pane = inner;
        if let Some(ex) = ed.explore.as_mut() {
            let git = ed.git_view.status_of(&ex.dir);
            list_cursor = draw_listing(buf, &ed.theme, ex, inner, true, (current.as_deref(), git), Rule::None);
            ed.mouse.add_spot(inner, Spot::Listing { tree: false });
        } else if ed.diff_viewer() {
            draw_versions(buf, ed, inner);
            if ed.focus == Focus::Editor {
                list_cursor = Some(Position::new(inner.x, inner.y));
            }
        } else {
            let bar = split_cursors(ed, &mut inner);
            (gutter, inner) = draw_window(buf, ed, inner);
            draw_prediction(buf, ed, inner, gutter);
            if let Some(bar) = bar {
                cursor_bar = true;
                draw_cursors(buf, ed, bar);
            }
            pane = inner;
            ed.mouse.add_spot(inner, Spot::Text { window: *id, gutter });
        }
        if rects.len() > 1 {
            draw_window_name(buf, ed, *rect, ed.focus == Focus::Editor);
        }
    }
    let border = ed.theme.base.patch(ed.theme.ui("window.border"));
    for (_, r) in rects.iter().filter(|(_, r)| r.right() < text_area.right()) {
        for y in r.top()..r.bottom() {
            buf.set_string(r.right(), y, "│", border);
        }
        ed.mouse.add_spot(Rect::new(r.right(), r.y, 1, r.height), Spot::Border);
    }
    let shell_cursor = shell_area.and_then(|rect| draw_terminal(buf, ed, rect));
    let agent_cursor = agent_area.and_then(|rect| draw_agents(buf, ed, rect));
    if agent_area.is_some() && agent_left && gutter > 0 {
        // So does the edge of the signs and line numbers right of it.
        ed.mouse.add_spot(Rect { width: 1, ..text_area }, Spot::AgentRule);
    }
    let mut box_drawn = false;
    if let Some((view, rect)) = boxed.and_then(|v| Some((v, page_box(text_area)?))) {
        list_cursor = draw_boxed_view(buf, ed, view, rect, current.as_deref());
        box_drawn = true;
    }
    ed.refresh_plugin_status();
    draw_status(buf, ed, status_area, cursor_bar);
    let cursor = draw_command_line(buf, ed, cmd_area);
    let room = match ed.focus {
        Focus::Editor => true,
        Focus::Terminal => shell_area.is_some(),
        Focus::Agent => agent_area.is_some(),
        _ => panel_area.is_some() || box_drawn,
    };
    let crowded_out = ed.focused_pane().filter(|p| !room && ed.pane_shown(*p));
    if !room && crowded_out.is_none() {
        // Too small a screen to show it: give the keys back to the file.
        ed.focus = Focus::Editor;
    }
    // A pane keeps them: what is typed for its program must not change the file.
    if crowded_out != std::mem::replace(&mut ed.crowded_out, crowded_out) {
        match crowded_out {
            Some(pane) => ed.say_crowded_out(pane),
            None if ed.message.as_ref().is_some_and(|m| m.text.starts_with(NO_ROOM)) => ed.message = None,
            None => {}
        }
    }
    draw_keymap_help(
        frame.buffer_mut(),
        ed,
        Rect {
            height: area.height - 2,
            ..area
        },
    );
    if ed.lsp.trust.pending.is_some() {
        draw_trust(frame.buffer_mut(), ed, area);
        return;
    }
    if let Some(pane) = ed.focused_pane() {
        let pane_cursor = match pane {
            Pane::Terminal => shell_cursor,
            Pane::Agent => agent_cursor,
        };
        // No cursor when the program hides it.
        if ed.ide.menu.is_some() {
            let base = ed.popup_style();
            draw_picker(frame.buffer_mut(), ed, text_area, base);
        }
        if let Some(pos) = cursor.or(pane_cursor) {
            frame.set_cursor_position(pos);
        }
        return;
    }
    if let Some(pos) = list_cursor {
        if ed.ide.menu.is_some() {
            let base = ed.popup_style();
            draw_picker(frame.buffer_mut(), ed, text_area, base);
        }
        draw_pointer(frame.buffer_mut(), ed, text_area, pos);
        frame.set_cursor_position(cursor.unwrap_or(pos));
        return;
    }

    // The mouse style can scroll the cursor out of view.
    let (text_pos, in_view) = {
        let (at, col) = ed.on_screen(ed.cursor, ed.cursor_display_col());
        let row = at.unwrap_or(0);
        let (rows, cols) = (pane.height as usize, pane.width.saturating_sub(gutter) as usize);
        let away = at.is_none() || row >= rows;
        let hidden = ed.is_adrift() && (away || col >= cols) || ed.diff_open() && away;
        let pos = Position {
            x: pane.x + gutter + if hidden { 0 } else { col as u16 },
            y: pane.y + if hidden { 0 } else { row as u16 },
        };
        (pos, !hidden)
    };
    ed.windows.set_cursor_place(text_pos);
    draw_overlays(frame.buffer_mut(), ed, text_area, gutter, text_pos);
    draw_pointer(frame.buffer_mut(), ed, text_area, text_pos);
    if in_view || cursor.is_some() {
        frame.set_cursor_position(cursor.unwrap_or(text_pos));
    }
}

/// Always above workbench panes; only a key or a click answers.
fn draw_trust(buf: &mut Buffer, ed: &mut Editor, area: Rect) {
    let Some(root) = ed.lsp.trust.pending.as_ref() else {
        return;
    };
    let width = area.width.min(76);
    let style = ed.popup_style();
    let path = root.display().to_string().escape_default().to_string();
    let inside = width.saturating_sub(2).max(1) as usize;
    let text: Vec<String> = [
        "Trust this workspace?",
        "Language servers can execute project code with your permissions.",
        "Only trust projects whose code you trust. This covers all of:",
        &path,
    ]
    .iter()
    .flat_map(|line| {
        let chars: Vec<char> = line.chars().collect();
        chars
            .chunks(inside)
            .map(|chunk| chunk.iter().collect::<String>())
            .collect::<Vec<_>>()
    })
    .collect();
    let height = area.height.min((text.len() + 3) as u16);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    fill(buf, rect, style);
    for (i, t) in text.iter().take(height.saturating_sub(1) as usize).enumerate() {
        buf.set_stringn(rect.x + 1, rect.y + i as u16, t, inside, style);
    }
    let y = rect.bottom().saturating_sub(1);
    let fully_shown = text.len() < height as usize && width >= 20;
    ed.lsp.trust.presented = fully_shown;
    if !fully_shown {
        ed.lsp.trust.yes = false;
        buf.set_stringn(rect.x, y, "Enlarge to trust / Esc", width as usize, style);
    } else {
        let chosen = style.patch(ed.theme.ui("menu.selected"));
        let of = |on: bool| if on { chosen } else { style };
        let (no, yes) = (Rect::new(rect.x, y, 12, 1), Rect::new(rect.x + 13, y, 7, 1));
        buf.set_stringn(no.x, y, " Restricted ", 12, of(!ed.lsp.trust.yes));
        buf.set_stringn(yes.x, y, " Trust ", 7, of(ed.lsp.trust.yes));
        ed.mouse.trust_buttons = Some((yes, no));
        let help = "Tab chooses, Enter confirms";
        if width as usize >= 22 + help.len() {
            buf.set_stringn(rect.x + 22, y, help, help.len(), style);
        }
    }
}

/// Draws a page of the control panel in `rect`. Returns where the cursor goes when it
/// has focus.
fn draw_view(
    buf: &mut Buffer,
    ed: &mut Editor,
    view: View,
    rect: Rect,
    rule: Rule,
    current: Option<&std::path::Path>,
) -> Option<Position> {
    let (cursor, spot) = match view {
        View::Files => {
            let focused = ed.focus == Focus::Tree && ed.explore.is_none();
            let tree = ed.tree.as_mut()?;
            let git = ed.git_view.status();
            let pos = draw_listing(buf, &ed.theme, tree, rect, focused, (current, git), rule);
            (pos, Spot::Listing { tree: true })
        }
        View::Search => (draw_search(buf, ed, rect, rule), Spot::Search),
        View::Git => (draw_git(buf, ed, rect, rule), Spot::Git),
        View::Plugins => (draw_plugins(buf, ed, rect, rule), Spot::Plugins),
        View::Theme => (draw_theme(buf, ed, rect, rule), Spot::Theme),
        View::Sessions => (draw_sessions(buf, ed, rect, rule), Spot::Sessions),
        View::Page(_, page) => (draw_page(buf, ed, page.name, rect, rule), Spot::Page),
        View::Agent => return None,
    };
    ed.mouse.add_spot(rect, spot);
    cursor
}

/// Where a page's box goes: the size of a picker, in the middle of `area`.
fn page_box(area: Rect) -> Option<Rect> {
    let (width, height) = picker_size(area);
    (width >= 20 && height >= 6).then(|| centered(area, width, height))
}

/// Draws a page in a box with a picker's border: its title row is in the top border,
/// and its keys are in the bottom one.
fn draw_boxed_view(
    buf: &mut Buffer,
    ed: &mut Editor,
    view: View,
    rect: Rect,
    current: Option<&std::path::Path>,
) -> Option<Position> {
    // Clicks on the border do nothing.
    ed.mouse.add_spot(rect, Spot::Cover);
    // The title row and the line beside a panel fall on the border.
    let page = Rect::new(rect.x + 1, rect.y, rect.width - 1, rect.height - 1);
    let cursor = draw_view(buf, ed, view, page, Rule::Right, current);
    let t = &ed.theme;
    let base = t.base.patch(t.ui("filetree"));
    let border = base.patch(t.ui("picker.border"));
    let title = base.patch(t.ui("picker.title"));
    let (right, bottom) = (rect.right() - 1, rect.bottom() - 1);
    // The top border goes on around the title's words.
    let blank: Vec<bool> = (rect.x..=right).map(|x| buf[(x, rect.y)].symbol() == " ").collect();
    let mut in_title = true;
    for x in rect.x + 1..right {
        let i = (x - rect.x) as usize;
        let edge = |i: usize| i == 0 || i == blank.len() - 1 || blank[i];
        if !blank[i] {
            if in_title {
                buf.set_style(Rect::new(x, rect.y, 1, 1), title);
            }
        } else if edge(i - 1) && edge(i + 1) {
            in_title &= i < 2;
            buf.set_string(x, rect.y, "─", border);
        }
    }
    buf.set_string(rect.x, rect.y, "╭", border);
    buf.set_string(right, rect.y, "╮", border);
    for y in rect.y + 1..bottom {
        buf.set_string(rect.x, y, "│", border);
        buf.set_string(right, y, "│", border);
    }
    let line = "─".repeat(rect.width as usize - 2);
    buf.set_string(rect.x, bottom, format!("╰{line}╯"), border);
    let keys = match view {
        View::Search => " Ctrl-j/k · Enter · Esc ",
        _ => " j/k · Enter · ? keys · Esc ",
    };
    if (keys.width() as u16) + 4 < rect.width {
        buf.set_string(rect.x + 2, bottom, keys, border);
    }
    cursor
}

/// The problems beside the pointer, or the right-click menu.
fn draw_pointer(buf: &mut Buffer, ed: &mut Editor, area: Rect, cursor: Position) {
    let base = ed.popup_style();
    if let Some(h) = &ed.mouse.hover {
        let width = h.lines.iter().map(line_width).max().unwrap_or(0) as u16 + 2;
        let height = h.lines.len().min(20) as u16;
        let rect = pointer::beside(area, h.at, width, height);
        if rect.height > 0 {
            let first = h.scroll.min(h.lines.len().saturating_sub(rect.height as usize));
            draw_panel(buf, rect, &h.lines[first..], base);
            ed.mouse.add_spot(rect, Spot::Hover);
        }
    }
    if let Some(menu) = &ed.mouse.context {
        let items = pointer::ITEMS;
        let width = items.iter().map(|(a, b, _)| a.len() + b.len() + 5).max().unwrap_or(0) as u16;
        let rect = pointer::beside(area, menu.at.unwrap_or(cursor), width, items.len() as u16);
        let chosen = base.patch(ed.theme.ui("menu.selected"));
        fill(buf, rect, base);
        for (i, (label, key, _)) in items.iter().take(rect.height as usize).enumerate() {
            let y = rect.y + i as u16;
            let style = if i == menu.selected { chosen } else { base };
            fill(buf, Rect { y, height: 1, ..rect }, style);
            let room = rect.width as usize;
            buf.set_stringn(rect.x, y, format!(" {label}"), room, style);
            if key.len() + 1 < room {
                let x = rect.right() - key.len() as u16 - 1;
                buf.set_string(x, y, key, style.add_modifier(Modifier::DIM));
            }
        }
        ed.mouse.add_spot(rect, Spot::Context);
    }
}

/// Draws the current document's text in `area`, with the theme page's temporary
/// theme when that is for this file. Returns the width of the signs and line
/// numbers.
fn draw_window(buf: &mut Buffer, ed: &mut Editor, mut area: Rect) -> (u16, Rect) {
    let split = split_versions(buf, ed, &mut area);
    let swapped = ed.theme_for_drawing();
    if swapped.is_some() {
        fill(buf, area, ed.theme.base);
    }
    let gutter = draw_window_text(buf, ed, area);
    ed.theme_drawn(swapped);
    if let Some((old_area, bar)) = split {
        if let Some(mut d) = ed.diff.take() {
            d.old.view.left = ed.view.left;
            let rows = d.rows.side(true, d.first, old_area.height as usize);
            draw_side(buf, ed, &mut d.old, old_area, &rows);
            ed.diff = Some(d);
        }
        draw_changes(buf, ed, bar);
    }
    (gutter, area)
}

/// Makes room in `area` for the older version of its file, when it has one open:
/// draws the titles and the line between, and returns where the older one goes, and
/// the row under both, empty when there is no room for it.
fn split_versions(buf: &mut Buffer, ed: &mut Editor, area: &mut Rect) -> Option<(Rect, Rect)> {
    ed.diff_here()?;
    let window = ed.windows.current();
    let d = ed.diff.as_mut()?;
    d.shown = area.width >= diff::MIN_WIDTH && area.height > 1;
    if !d.shown {
        return None;
    }
    let bar = Rect { height: 1, ..*area };
    let changes = Rect {
        y: area.bottom() - 1,
        height: u16::from(area.height > 5),
        ..*area
    };
    let half = Rect {
        y: area.y + 1,
        height: area.height - 1 - changes.height,
        width: (area.width - 1) / 2,
        ..*area
    };
    *area = Rect {
        x: half.right() + 1,
        width: area.width - half.width - 1,
        ..half
    };
    let t = &ed.theme;
    let style = t.base.patch(t.ui("statusline")).patch(t.ui("window.name"));
    fill(buf, bar, style);
    let room = area.width as usize - 4;
    buf.set_string(
        half.x,
        bar.y,
        cut(&format!(" {}", d.titles[0]), half.width as usize),
        style,
    );
    buf.set_string(area.x, bar.y, cut(&format!(" {}", d.titles[1]), room), style);
    buf.set_string(area.right() - 2, bar.y, "×", style);
    for y in half.top()..half.bottom() {
        buf.set_string(half.right(), y, "│", t.base.patch(t.ui("window.border")));
    }
    let close = Rect {
        x: area.right() - 3,
        width: 3,
        ..bar
    };
    ed.mouse.add_spot(bar, Spot::DiffBar(window));
    ed.mouse.add_spot(close, Spot::DiffClose(window));
    ed.mouse.add_spot(half, Spot::Diff(window));
    Some((half, changes))
}

/// Takes the last row of `area` for the bar about the cursors, when there are several
/// and a mouse to click it with.
fn split_cursors(ed: &Editor, area: &mut Rect) -> Option<Rect> {
    if !ed.many_cursors() || !(ed.opts.mouse || ed.gui()) || area.height < 6 {
        return None;
    }
    area.height -= 1;
    Some(Rect {
        y: area.bottom(),
        height: 1,
        ..*area
    })
}

/// Draws that bar: how many there are, or in Caret mode which one is picked, and what
/// can be done with them.
fn draw_cursors(buf: &mut Buffer, ed: &mut Editor, bar: Rect) {
    let t = &ed.theme;
    let style = t.base.patch(t.ui("statusline")).patch(t.ui("window.name"));
    fill(buf, bar, style);
    ed.mouse.add_spot(bar, Spot::Cursors(None));
    let (n, choosing) = (ed.cursor_count(), ed.choosing());
    // As wide in both, so that what is clicked next stays where it is.
    let width = format!("Caret {n} of {n}").len();
    let label = if choosing {
        format!("Caret {} of {n}", ed.cursor_number())
    } else {
        format!("{n} cursors")
    };
    let label = format!(" {label:<width$} ");
    let mut x = buf.set_stringn(bar.x, bar.y, label, bar.width as usize, style).0;
    let undo = ed.can_undo_cursor();
    let last = if choosing {
        ("done", "cursor.done")
    } else {
        ("clear", "cursor.clear")
    };
    let items = [
        ("< prev", "cursor.prev"),
        ("next >", "cursor.next"),
        ("remove", "cursor.remove"),
        ("undo", "cursor.undo"),
        last,
    ];
    for (text, action) in items {
        if action == "cursor.remove" && !choosing {
            continue;
        }
        let spot = Rect {
            x,
            width: text.len() as u16 + 2,
            ..bar
        };
        if spot.right() > bar.right() {
            break;
        }
        let dim = action == "cursor.undo" && !undo;
        let style = if dim { style.add_modifier(Modifier::DIM) } else { style };
        buf.set_string(x, bar.y, format!(" {text} "), style);
        ed.mouse.add_spot(spot, Spot::Cursors(Some(action)));
        x = spot.right() + 1;
    }
}

/// Draws the row under two versions: the way to the change before and after, which
/// one this is, and a line with a mark where each is.
fn draw_changes(buf: &mut Buffer, ed: &mut Editor, bar: Rect) {
    let line = ed.line();
    let Some(d) = ed.diff.as_ref().filter(|_| bar.height > 0) else {
        return;
    };
    let window = ed.windows.current();
    let t = &ed.theme;
    let style = t.base.patch(t.ui("statusline")).patch(t.ui("window.name"));
    fill(buf, bar, style);
    let (count, here) = (d.changes(), d.change_here(line));
    let place = match here {
        _ if count == 0 => "no changes".to_string(),
        Some(n) => format!("{} of {count}", n + 1),
        None => crate::session::plural(count, "change"),
    };
    let mut x = bar.x;
    for (text, next) in [
        (" < prev ", Some(false)),
        (&*format!(" {place} "), None),
        (" next > ", Some(true)),
    ] {
        let room = bar.right() - x;
        let end = buf.set_stringn(x, bar.y, text, room as usize, style).0;
        if let Some(next) = next {
            let spot = Rect {
                x,
                width: end - x,
                ..bar
            };
            ed.mouse.add_spot(spot, Spot::DiffStep(window, next));
        }
        x = end;
    }
    let map = Rect {
        x: x + 1,
        width: bar.right().saturating_sub(x + 2),
        ..bar
    };
    if map.width < 8 {
        return;
    }
    buf.set_string(map.x, map.y, "─".repeat(map.width as usize), style);
    // This one last, over others in the same place.
    for n in (0..count).filter(|n| Some(*n) != here).chain(here) {
        let sign = match d.kind_of(n) {
            Kind::Added => "sign.added",
            Kind::Removed => "sign.removed",
            _ => "sign.changed",
        };
        let style = t.ui(sign).fg.map_or(style, |c| style.fg(c));
        let (mark, style) = if Some(n) == here {
            ("◆", style.add_modifier(Modifier::BOLD))
        } else {
            ("■", style)
        };
        buf.set_string(map.x + d.column_of(n, map.width), map.y, mark, style);
    }
    ed.mouse.add_spot(map, Spot::DiffMap(window));
}

/// Draws two versions from git in `area`.
fn draw_versions(buf: &mut Buffer, ed: &mut Editor, mut area: Rect) {
    let Some((old_area, bar)) = split_versions(buf, ed, &mut area) else {
        buf.set_string(
            area.x,
            area.y,
            cut("Not enough room", area.width as usize),
            ed.theme.base,
        );
        return;
    };
    ed.mouse.add_spot(area, Spot::Diff(ed.windows.current()));
    let Some(mut d) = ed.diff.take() else { return };
    d.height = area.height as usize;
    d.scroll(0);
    let left = d.old.view.left;
    if let Some(all) = &mut d.all {
        draw_commit(buf, ed, all, (d.first, left), old_area, area);
        ed.diff = Some(d);
        return draw_changes(buf, ed, bar);
    }
    let (old, new) = [true, false].map(|old| d.rows.side(old, d.first, d.height)).into();
    draw_side(buf, ed, &mut d.old, old_area, &old);
    if let Some(side) = &mut d.new {
        side.view.left = left;
        draw_side(buf, ed, side, area, &new);
    }
    ed.diff = Some(d);
    draw_changes(buf, ed, bar);
}

/// Draws the files of a commit under each other, from row `first`, on two sides.
fn draw_commit(
    buf: &mut Buffer,
    ed: &mut Editor,
    all: &mut diff::All,
    (first, left): (usize, usize),
    old_area: Rect,
    new_area: Rect,
) {
    use diff::AllRow;
    let line = Rect {
        width: new_area.right() - old_area.x,
        height: 1,
        ..old_area
    };
    let width = line.width as usize;
    let parts = all.parts.clone();
    let shown: Vec<AllRow> = all
        .rows
        .iter()
        .skip(first)
        .take(new_area.height as usize)
        .copied()
        .collect();
    let mut at = 0;
    while at < shown.len() {
        let y = old_area.y + at as u16;
        let row = Rect { y, ..line };
        let t = &ed.theme;
        let dim = t.base.patch(t.ui("nontext"));
        at += 1;
        match shown[at - 1] {
            AllRow::Line(n, from) => {
                // The lines that follow it in the file, in one go.
                let more = shown[at..].iter().zip(from + 1..);
                let count = 1 + more.take_while(|(r, next)| **r == AllRow::Line(n, *next)).count();
                at += count - 1;
                let part = &parts[n];
                let path = part.change.path.as_ref();
                if all.sides[n].is_none() {
                    let old = ed.make_side(path, part.old.clone());
                    all.sides[n] = Some((old, ed.make_side(path, part.new.clone())));
                }
                let Some((old, new)) = &mut all.sides[n] else { continue };
                for (side, area, is_old) in [(old, old_area, true), (new, new_area, false)] {
                    side.view.left = left;
                    let area = Rect {
                        y,
                        height: count as u16,
                        ..area
                    };
                    draw_side(buf, ed, side, area, &part.side(is_old, from, count));
                }
            }
            AllRow::Title(n) => {
                let bar = t.base.patch(t.ui("statusline"));
                fill(buf, row, bar);
                let color = t.ui(parts[n].change.state.theme_key()).fg;
                let style = color.map_or(bar, |c| bar.fg(c)).add_modifier(Modifier::BOLD);
                buf.set_string(row.x, y, cut(&format!(" {}", parts[n].title()), width), style);
            }
            AllRow::Note(n) => {
                fill(buf, row, t.base);
                let note = parts[n].note.as_deref().unwrap_or_default();
                buf.set_string(row.x, y, cut(&format!("   {note}"), width), dim);
            }
            AllRow::Gap => {
                fill(buf, row, t.base);
                buf.set_string(row.x, y, cut("  ⋯", width), dim);
            }
            AllRow::Blank => fill(buf, row, t.base),
            AllRow::More(n) => {
                fill(buf, row, t.base);
                let text = format!(" {n} more files: Enter on one in the list shows it");
                buf.set_string(row.x, y, cut(&text, width), dim);
            }
        }
    }
}

/// Puts the prediction at the cursor over a window that is drawn. The rest of the
/// cursor's line goes after it, and the rows below move down for its other lines.
fn draw_prediction(buf: &mut Buffer, ed: &mut Editor, area: Rect, gutter: u16) {
    ed.predict.drawn = None;
    let Some(text) = ed.prediction() else { return };
    let col = ed.cursor_display_col();
    let (Some(row), at) = ed.on_screen(ed.cursor, col) else {
        return;
    };
    let from = area.x + gutter;
    let (x, y) = (from as usize + at, area.y as usize + row);
    if x >= area.right() as usize || y >= area.bottom() as usize {
        return;
    }
    let (x, y) = (x as u16, y as u16);
    let t = &ed.theme;
    let style = Some(t.ui("prediction")).filter(|s| *s != Style::default());
    let style = t
        .base
        .patch(style.unwrap_or(t.ui("nontext").add_modifier(Modifier::DIM)));
    let lines: Vec<&str> = text.split('\n').collect();
    let added = (lines.len() as u16 - 1).min(area.bottom() - 1 - y);
    let tail: Vec<_> = (x..area.right()).map(|x| buf[(x, y)].clone()).collect();
    if added > 0 {
        for to in (y + 1 + added..area.bottom()).rev() {
            for x in area.left()..area.right() {
                buf[(x, to)] = buf[(x, to - added)].clone();
            }
        }
        let blank = Rect::new(area.x, y + 1, area.width, added);
        fill(buf, blank, t.base);
    }
    let left = ed.view.left;
    for (i, line) in lines.iter().enumerate().take(added as usize + 1) {
        let y = y + i as u16;
        // The first line keeps the colour behind the cursor's.
        let back = if i == 0 {
            tail[0].bg
        } else {
            style.bg.unwrap_or_default()
        };
        let style = style.bg(back);
        let (mut col, skip, start) = if i == 0 { (col, col, x) } else { (0, left, from) };
        if i == 0 {
            fill(buf, Rect::new(x, y, area.right() - x, 1), Style::new().bg(back));
        }
        let room = (area.right() - start) as usize;
        let mut end = start;
        for c in line.chars() {
            let w = char_width(c, col, ed.opts.tabstop);
            let shown = if c == '\t' { " ".repeat(w) } else { c.to_string() };
            if col >= skip {
                let at = col - skip;
                if at + w > room {
                    // There is more than fits.
                    buf.set_string(area.right() - 1, y, "…", style);
                    end = area.right();
                    break;
                }
                buf.set_string(start + at as u16, y, shown, style);
                end = start + (at + w) as u16;
            }
            col += w;
        }
        if i + 1 == lines.len() {
            for (x, cell) in (end..area.right()).zip(&tail) {
                buf[(x, y)] = cell.clone();
            }
        }
    }
    ed.predict.drawn = (added > 0).then_some((area, y, added));
}

/// Draws one version that can't be edited, `rows` saying which line goes where.
fn draw_side(buf: &mut Buffer, ed: &mut Editor, side: &mut diff::Side, area: Rect, rows: &[RowLine]) {
    ed.with_side(side, |ed| {
        let gutter = if ed.opts.number {
            ed.doc.len_lines().to_string().len().max(3) as u16 + 1
        } else {
            0
        };
        ed.view.top = rows.iter().find_map(|r| r.0).unwrap_or(0);
        let highlights = ed.highlights(ed.view.top, area.height as usize);
        let shown = Shown {
            rows,
            pieces: &[],
            cursor: false,
        };
        draw_text(
            buf,
            ed,
            area,
            (gutter, 0),
            &LineSigns::new(),
            highlights.as_deref(),
            &shown,
        );
    });
}

/// Draws the current document's text in `area`, scrolled to show the cursor.
/// Returns the width of the signs and line numbers.
fn draw_window_text(buf: &mut Buffer, ed: &mut Editor, area: Rect) -> u16 {
    let numbers = if ed.opts.number || ed.opts.relativenumber {
        ed.doc.len_lines().to_string().len().max(3) as u16 + 1
    } else {
        0
    };
    // The sign column: two columns a sign, always there unless `signcolumn=no`.
    let plugin_signs = plugin_signs(ed);
    let signs = if ed.opts.signcolumn == "no" {
        0
    } else {
        2 * sign_slots(ed, &plugin_signs)
    };
    let gutter = numbers + signs;
    let body_width = area.width.saturating_sub(gutter);
    ed.scroll_to_cursor(area.height as usize, body_width as usize);
    let highlights = ed.highlights(ed.view.top, area.height as usize);
    let (rows, pieces) = ed.pieces_shown(area.height as usize);
    let shown = Shown {
        rows: &rows,
        pieces: &pieces,
        cursor: true,
    };
    draw_text(
        buf,
        ed,
        area,
        (gutter, signs),
        &plugin_signs,
        highlights.as_deref(),
        &shown,
    );
    gutter
}

/// The pane's own colours, for programs that ask.
fn pane_colors(base: Style) -> [Option<(u8, u8, u8)>; 2] {
    [base.fg, base.bg].map(|c| match c {
        Some(Color::Rgb(r, g, b)) => Some((r, g, b)),
        _ => None,
    })
}

/// Draws the terminal pane, starting its shell if need be. Returns its cursor.
fn draw_terminal(buf: &mut Buffer, ed: &mut Editor, area: Rect) -> Option<Position> {
    let bar = Rect { height: 1, ..area };
    let body = Rect {
        y: area.y + 1,
        height: area.height - 1,
        ..area
    };
    let base = ed.theme.base;
    fill(buf, body, base);
    if let Err(e) = ed.shell.fit(body.height as usize, body.width as usize) {
        ed.hide_pane(Pane::Terminal);
        ed.error(e);
        return None;
    }
    let [fg, bg] = pane_colors(base);
    ed.shell.set_colors(fg, bg);
    ed.mouse.add_spot(bar, Spot::PaneBar(Pane::Terminal));
    ed.mouse.add_spot(body, Spot::Pane(Pane::Terminal));

    let t = &ed.theme;
    let mut style = t.base.patch(t.ui("statusline")).patch(t.ui("window.name"));
    if ed.focus == Focus::Terminal {
        style = style.patch(t.ui("menu.selected")).patch(t.ui("window.name.current"));
    }
    fill(buf, bar, style);
    let title = format!(" {}{}", Pane::Terminal.title(), shell_title(&ed.shell));
    buf.set_stringn(bar.x, bar.y, title, bar.width as usize, style);
    draw_shell(buf, t, &mut ed.shell, body)
}

/// What a pane's top row says about its program.
fn shell_title(shell: &Shell) -> String {
    let mut title = String::new();
    if let Some(e) = shell.emulator().filter(|e| !e.screen.title.is_empty()) {
        title += &format!("  {}", e.screen.title);
    }
    if let Some(result) = shell.result() {
        title += &format!("  {result}");
    }
    if shell.back > 0 {
        title += &format!("  ({} lines back)", shell.back);
    }
    title
}

/// Draws the agent panel: its tabs, and the active one or two side by side. Returns
/// the active one's cursor.
fn draw_agents(buf: &mut Buffer, ed: &mut Editor, mut area: Rect) -> Option<Position> {
    // A line between it and the code.
    area.width -= 1;
    let mut rule = Rect { width: 1, ..area };
    if ed.agent_on_left() {
        rule.x = area.right();
    } else {
        area.x += 1;
    }
    let base = ed.theme.base;
    let border = base.patch(ed.theme.ui("window.border"));
    let upright = |buf: &mut Buffer, r: Rect| {
        for y in r.top()..r.bottom() {
            buf.set_string(r.x, y, "│", border);
        }
    };
    upright(buf, rule);
    let bar = Rect { height: 1, ..area };
    let body = Rect {
        y: area.y + 1,
        height: area.height - 1,
        ..area
    };
    fill(buf, body, base);
    let active = ed.agent.active();
    let halves = ed.agent.halves().zip(ed.agent.place_halves(body));
    ed.agent.both = halves.is_some();
    let shown = match halves {
        Some(([l, r], [left, _, right])) => vec![(l, left), (r, right)],
        None => vec![(active, body)],
    };
    let [fg, bg] = pane_colors(base);
    for i in 0..ed.agent.tabs().len() {
        let place = shown.iter().find(|(tab, _)| *tab == i).map(|(_, r)| *r);
        let tab = &mut ed.agent.tabs_mut()[i];
        // Those that aren't shown start too, and get their size when they are.
        if place.is_some() || !tab.running() {
            let r = place.unwrap_or(body);
            if let Err(e) = tab.fit(r.height as usize, r.width as usize) {
                ed.remove_agent(i);
                ed.error(e);
                return None;
            }
        }
        tab.set_colors(fg, bg);
    }
    ed.mouse.add_spot(bar, Spot::PaneBar(Pane::Agent));
    draw_agent_tabs(buf, ed, bar);
    for (i, r) in &shown {
        let spot = if *i == active {
            Spot::Pane(Pane::Agent)
        } else {
            Spot::AgentHalf(*i)
        };
        ed.mouse.add_spot(*r, spot);
    }
    if let Some((_, [_, line, _])) = halves {
        upright(buf, line);
        ed.mouse.add_spot(line, Spot::AgentSplit);
    }
    // One column is hard to hit, so the end of the text left of it counts too.
    let wide = Rect {
        x: rule.x - 1,
        y: rule.y + 1,
        width: 2,
        height: rule.height - 1,
    };
    ed.mouse.add_spot(wide, Spot::AgentRule);
    let mut cursor = None;
    for (i, r) in shown {
        let at = draw_shell(buf, &ed.theme, &mut ed.agent.tabs_mut()[i], r);
        if i == active {
            cursor = at;
        }
    }
    cursor
}

/// Draws a tab for each agent, with a mark that closes it, then one that adds a tab
/// and what the active one is doing.
fn draw_agent_tabs(buf: &mut Buffer, ed: &mut Editor, bar: Rect) {
    let t = &ed.theme;
    let base = t.base.patch(t.ui("tabline"));
    let current = base.patch(t.ui("menu.selected")).patch(t.ui("tabline.current"));
    let line = base.patch(t.ui("window.border"));
    fill(buf, bar, base);
    let names = ed.agent.names();
    let active = ed.agent.active();
    let halves = ed.agent.halves().filter(|_| ed.agent.both).unwrap_or([active; 2]);
    // The name, three spaces, the mark that closes it and the line after it.
    let width = |i: usize| names[i].width() + 5;
    let add = 3;
    let end = bar.right() - add;
    let room = (end - bar.x) as usize;
    // From the first tab that leaves room for the active one and both marks.
    let mut first = 0;
    if (0..names.len()).map(width).sum::<usize>() > room {
        while first < active && (first..=active).map(width).sum::<usize>() + 2 > room {
            first += 1;
        }
    }
    let mut spots = Vec::new();
    let mut x = bar.x;
    if first > 0 {
        x = buf.set_stringn(x, bar.y, "<", 1, base).0;
    }
    for (i, name) in names.iter().enumerate().skip(first) {
        let left = (end - x) as usize;
        if i > first && width(i) + usize::from(i + 1 < names.len()) > left {
            x = buf.set_stringn(x, bar.y, ">", left, base).0;
            break;
        }
        let mut style = base;
        if i == active {
            style = current.add_modifier(Modifier::BOLD);
        } else if halves.contains(&i) {
            style = current.add_modifier(Modifier::DIM);
        }
        // Too long a name still leaves room to close it.
        let name_room = left.saturating_sub(4);
        let from = x;
        x = buf.set_stringn(x, bar.y, format!(" {name}"), name_room, style).0;
        spots.push((from, x, Spot::AgentTab(i)));
        let mark = x;
        x = buf.set_stringn(x, bar.y, " × ", 3, style).0;
        spots.push((mark, x, Spot::AgentClose(i)));
        x = buf.set_stringn(x, bar.y, "│", 1, line).0;
    }
    buf.set_string(x, bar.y, " + ", base);
    spots.push((x, x + add, Spot::AgentAdd));
    x += add;
    let title = shell_title(ed.agent.tab());
    buf.set_stringn(x, bar.y, title, (bar.right() - x) as usize, base);
    for (from, to, spot) in spots {
        ed.mouse.add_spot(Rect::new(from, bar.y, to - from, 1), spot);
    }
}

/// Draws what a program shows. Returns its cursor, unless it hides that.
fn draw_shell(buf: &mut Buffer, t: &Theme, shell: &mut Shell, body: Rect) -> Option<Position> {
    shell.visible = true;
    let (base, back) = (t.base, shell.back);
    let screen = &shell.emulator()?.screen;
    let selection = t.ui("selection");
    let mut symbol = String::new();
    for y in 0..body.height {
        let Some(row) = screen.row(y as usize, back) else {
            continue;
        };
        for (x, cell) in (body.left()..body.right()).zip(&row.cells) {
            symbol.clear();
            symbol.push(cell.c);
            let to = &mut buf[(x, body.y + y)];
            to.set_style(base.patch(cell.style));
            if shell.is_selected(y as usize, (x - body.x) as usize) {
                to.set_style(selection);
            }
            if let Some(marks) = &cell.marks {
                symbol += marks;
                // Marks that would make it wider than its cells are left out.
                let cells = if cell.part == Part::Wide { 2 } else { 1 };
                if symbol.width() != cells {
                    symbol.truncate(cell.c.len_utf8());
                }
            }
            to.set_symbol(&symbol);
        }
    }
    let (row, col) = screen.cursor();
    let shown = screen.modes.show_cursor && back == 0;
    shown.then(|| Position::new(body.x + col as u16, body.y + row as u16))
}

/// Draws the name of the current document on the last row of `rect`.
fn draw_window_name(buf: &mut Buffer, ed: &Editor, rect: Rect, focused: bool) {
    let t = &ed.theme;
    let mut style = t.base.patch(t.ui("statusline")).patch(t.ui("window.name"));
    if focused {
        style = style.patch(t.ui("menu.selected")).patch(t.ui("window.name.current"));
    }
    let row = Rect::new(rect.x, rect.bottom() - 1, rect.width, 1);
    fill(buf, row, style);
    let name = ed.doc.path.as_deref().map_or("[No Name]".into(), crate::ide::rel_path);
    let mark = if ed.doc.is_modified() { " +" } else { "" };
    // Cut from the left, so the file's own name stays.
    let room = (rect.width as usize).saturating_sub(2 + mark.len());
    let cut = name.chars().count().saturating_sub(room);
    let name = if cut > 0 {
        format!("<{}", name.chars().skip(cut + 1).collect::<String>())
    } else {
        name
    };
    buf.set_stringn(row.x, row.y, format!(" {name}{mark}"), row.width as usize, style);
}

/// Draws the tab line: ` 1 main.rs + `, the number being the one `buffer.1` and
/// the like take. When they don't all fit, the shown file's tab stays in view
/// and `<` and `>` stand for the ones cut off. Returns where each tab went.
fn draw_tabs(buf: &mut Buffer, t: &Theme, tabs: &[Tab], row: Rect) -> Vec<(usize, Rect)> {
    let mut placed = Vec::new();
    let base = t.base.patch(t.ui("tabline"));
    let current = base.patch(t.ui("menu.selected")).patch(t.ui("tabline.current"));
    fill(buf, row, base);
    let texts: Vec<String> = tabs
        .iter()
        .enumerate()
        .map(|(i, tab)| format!(" {} {}", i + 1, tab.label))
        .collect();
    let width = |i: usize| UnicodeWidthStr::width(texts[i].as_str()) + if tabs[i].modified { 3 } else { 1 };
    let shown = tabs.iter().position(|tab| tab.current).unwrap_or(0);
    let room = row.width as usize;
    // From the first tab that leaves room for the shown one and both marks.
    let mut first = 0;
    if (0..tabs.len()).map(width).sum::<usize>() > room {
        while first < shown && (first..=shown).map(width).sum::<usize>() + 2 > room {
            first += 1;
        }
    }
    let mut x = row.x;
    if first > 0 {
        x = buf.set_stringn(x, row.y, "<", room, base).0;
    }
    for (i, tab) in tabs.iter().enumerate().skip(first) {
        let left = (row.right() - x) as usize;
        let last = i + 1 == tabs.len();
        if i > first && width(i) + usize::from(!last) > left {
            buf.set_string(row.right() - 1, row.y, ">", base);
            break;
        }
        let style = if tab.current { current } else { base };
        let start = x;
        x = buf.set_stringn(x, row.y, &texts[i], left, style).0;
        if tab.modified {
            let left = (row.right() - x) as usize;
            x = buf
                .set_stringn(x, row.y, " +", left, style.patch(t.ui("tabline.modified")))
                .0;
        }
        x = buf.set_stringn(x, row.y, " ", (row.right() - x) as usize, style).0;
        placed.push((i, Rect::new(start, row.y, x - start, 1)));
    }
    placed
}

/// Draws the dock: an icon for each view, the one shown standing out. Along the
/// top or bottom there is room for their names too.
fn draw_dock(buf: &mut Buffer, ed: &mut Editor, strip: Rect) {
    let t = &ed.theme;
    let base = t.base.patch(t.ui("tabline"));
    let current = base.patch(t.ui("menu.selected")).patch(t.ui("tabline.current"));
    let border = base.patch(t.ui("filetree.border"));
    fill(buf, strip, base);
    let flat = matches!(ed.opts.dockside.as_str(), "top" | "bottom");
    let mut icons = strip;
    if !flat {
        icons.width -= 1;
        let mut rule_x = strip.x;
        if ed.opts.dockside == "left" {
            rule_x = icons.right();
        } else {
            icons.x += 1;
        }
        for y in strip.top()..strip.bottom() {
            buf.set_string(rule_x, y, "│", border);
        }
    }
    let mut spots = vec![(strip, Spot::Dock(None))];
    let mut at = Position::new(icons.x, icons.y);
    let views = ed.dock_views();
    // Names beside the icons, when there is room for them all.
    let all: usize = views.iter().map(|v| v.label().1.len() + 4).sum();
    let named = flat && all <= icons.width as usize;
    for view in views {
        if !icons.contains(at) {
            break;
        }
        let (icon, name) = view.label();
        let text = if named {
            format!(" {icon} {name} ")
        } else {
            format!(" {icon} ")
        };
        let style = if ed.view_shown(view) { current } else { base };
        let room = (icons.right() - at.x) as usize;
        let end = buf.set_stringn(at.x, at.y, &text, room, style).0;
        spots.push((Rect::new(at.x, at.y, end - at.x, 1), Spot::Dock(Some(view))));
        if flat {
            at.x = end;
        } else {
            at.y += 1;
        }
    }
    for (rect, spot) in spots {
        ed.mouse.add_spot(rect, spot);
    }
}

/// The side of a listing with a line between it and the text.
#[derive(Clone, Copy, PartialEq)]
enum Rule {
    None,
    Left,
    Right,
}

/// Draws the search view: its name, the query, how much it found, then each
/// file's results under its name. Returns where the cursor goes when it has
/// focus.
fn draw_search(buf: &mut Buffer, ed: &mut Editor, rect: Rect, side: Rule) -> Option<Position> {
    let t = &ed.theme;
    let base = t.base.patch(t.ui("filetree"));
    let border = base.patch(t.ui("filetree.border"));
    let dim = base.add_modifier(Modifier::DIM);
    fill(buf, rect, base);
    let left = side == Rule::Left;
    for y in rect.top()..rect.bottom() {
        buf.set_string(if left { rect.x } else { rect.right() - 1 }, y, "│", border);
    }
    let inner = Rect {
        x: rect.x + u16::from(left),
        width: rect.width - 1,
        ..rect
    };
    if inner.height <= search::HEAD || inner.width < 4 {
        return None;
    }
    let focused = ed.focus == Focus::Search && ed.explore.is_none();
    let x = inner.x + 1;
    let width = inner.width as usize - 1;
    buf.set_stringn(x, inner.y, "Search", width, base.patch(t.ui("filetree.title")));

    // The query, on a field of its own colour, showing its end.
    let field = base.patch(t.ui("filetree.selected"));
    fill(buf, Rect::new(x, inner.y + 1, width as u16 - 1, 1), field);
    let room = width - 2;
    let mut start = 0;
    while UnicodeWidthStr::width(&ed.finds.query[start..]) > room {
        start += ed.finds.query[start..].chars().next().map_or(1, char::len_utf8);
    }
    let end = buf.set_stringn(x, inner.y + 1, &ed.finds.query[start..], room, field).0;

    let (hits, files) = ed.finds.count();
    let some = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let status = if ed.finds.query.is_empty() {
        "Type to search the project".to_string()
    } else if ed.finds.searching() && hits == 0 {
        "Searching…".to_string()
    } else if hits == 0 {
        "Nothing found".to_string()
    } else {
        let more = if ed.finds.cut { "+" } else { "" };
        format!("{hits}{more} in {}", some(files, "file"))
    };
    buf.set_stringn(x, inner.y + 2, status, width, dim);

    let rows = (inner.height - search::HEAD) as usize;
    ed.finds.scroll(rows);
    let found = base.patch(t.ui("search"));
    let needle = ed.finds.query.chars().count();
    for (i, row) in ed.finds.rows.iter().enumerate().skip(ed.finds.top).take(rows) {
        let y = inner.y + search::HEAD + (i - ed.finds.top) as u16;
        let selected = i == ed.finds.selected;
        let on = |s: Style| {
            if selected {
                s.patch(t.ui("filetree.selected"))
            } else {
                s
            }
        };
        if selected {
            buf.set_style(Rect::new(inner.x, y, inner.width, 1), t.ui("filetree.selected"));
        }
        match *row {
            search::Row::File(f) => {
                let f = &ed.finds.files[f];
                let mark = if f.folded { "▸" } else { "▾" };
                let count = f.hits.len().to_string();
                let room = width.saturating_sub(count.len() + 4);
                // The file's own name, then its folder while there is room.
                let name = f.path.file_name().unwrap_or_default().to_string_lossy();
                let folder = f.path.parent().map(|p| p.to_string_lossy()).unwrap_or_default();
                let after = buf
                    .set_stringn(
                        x,
                        y,
                        format!("{mark} {name}"),
                        room + 2,
                        on(base.patch(t.ui("filetree.directory"))),
                    )
                    .0;
                let left = (room + 2).saturating_sub((after - x) as usize + 1);
                buf.set_stringn(after + 1, y, folder, left, on(dim));
                let at = inner.right().saturating_sub(count.len() as u16 + 1);
                buf.set_string(at.max(after), y, &count, on(dim));
            }
            search::Row::Hit(f, h) => {
                let hit = &ed.finds.files[f].hits[h];
                let chars: Vec<char> = hit.text.chars().collect();
                let indent = chars.iter().take_while(|c| c.is_whitespace()).count().min(hit.col);
                // From the line's first word, or nearer the match when that is far in.
                let room = width.saturating_sub(4);
                let far = hit.col - indent + needle > room;
                let from = if far { hit.col.saturating_sub(room / 4) } else { indent };
                let mut at = x + 2;
                if far {
                    at = buf.set_stringn(at, y, "…", 1, on(dim)).0;
                }
                let new = ed.replacement_typed();
                let all = match new {
                    Some(_) => crate::finder::matches(&chars, &ed.finds.query),
                    None => vec![hit.col],
                };
                let gone = found.add_modifier(Modifier::CROSSED_OUT);
                for (n, c) in chars.iter().enumerate().skip(from) {
                    let w = char_width(*c, 0, 1) as u16;
                    if at + w > inner.right() {
                        break;
                    }
                    let c = if c.is_control() { ' ' } else { *c };
                    let hot = all.iter().any(|m| (*m..m + needle).contains(&n));
                    let style = match hot {
                        true if new.is_some() => gone,
                        true => found,
                        false => on(base),
                    };
                    buf.set_string(at, y, c.to_string(), style);
                    at += if c == ' ' { 1 } else { w };
                    // What `:Replace` would put there.
                    if let Some(new) = new.filter(|_| all.iter().any(|m| m + needle == n + 1)) {
                        let left = inner.right().saturating_sub(at) as usize;
                        at = buf.set_stringn(at, y, new, left, on(base.patch(t.ui("sign.added")))).0;
                    }
                }
            }
        }
    }
    focused.then_some(Position { x: end, y: inner.y + 1 })
}

/// Draws the theme page: its name, the selected value's full name, then every
/// value with a sample and its colour. The page itself has the real theme's
/// colours, so it stays readable. Returns where the cursor goes when it has
/// focus.
fn draw_theme(buf: &mut Buffer, ed: &mut Editor, rect: Rect, side: Rule) -> Option<Position> {
    use crate::theme_view::{HEAD, Item};
    let page = ed.theme_rows();
    let t = &ed.theme;
    let v = &mut ed.theme_view;
    let base = t.base.patch(t.ui("filetree"));
    let title = base.patch(t.ui("filetree.title"));
    let dim = base.add_modifier(Modifier::DIM);
    fill(buf, rect, base);
    let left = side == Rule::Left;
    let rule_x = if left { rect.x } else { rect.right() - 1 };
    for y in rect.top()..rect.bottom() {
        buf.set_string(rule_x, y, "│", base.patch(t.ui("filetree.border")));
    }
    let x = rect.x + u16::from(left) + 1;
    let width = rect.width.saturating_sub(3) as usize;
    let rows = rect.height.saturating_sub(HEAD) as usize;
    if width < 4 || rows == 0 {
        return None;
    }
    let unsaved = if v.changed() { " (not saved)" } else { "" };
    let name = format!("Theme: {} ▾{unsaved}", v.draft.name);
    buf.set_stringn(x, rect.y, name, width, title);
    match (v.problem, &v.selected) {
        (Some(p), _) => buf.set_stringn(x, rect.y + 1, p, width, base.patch(t.ui("message.error"))),
        (_, Some(i)) => buf.set_stringn(x, rect.y + 1, i.full_name(), width, dim),
        _ => (x, 0),
    };

    let at = page
        .iter()
        .position(|r| Some(&r.item) == v.selected.as_ref())
        .unwrap_or(0);
    v.height = rows;
    if std::mem::take(&mut v.follow) {
        // With the heading above it, for the first of a group.
        let above = at - usize::from(at > 0 && matches!(page[at - 1].item, Item::Heading(_)));
        v.top = v.top.max((at + 1).saturating_sub(rows)).min(above);
    }
    v.top = v.top.min(page.len().saturating_sub(rows));
    let right = x + width as u16;
    let mut cursor = Position { x, y: rect.y + HEAD };
    for (i, r) in page.iter().enumerate().skip(v.top).take(rows) {
        let y = rect.y + HEAD + (i - v.top) as u16;
        if matches!(r.item, Item::Heading(_)) {
            buf.set_stringn(x, y, &r.label, width, title);
            continue;
        }
        let row = if i == at {
            base.patch(t.ui("filetree.selected"))
        } else {
            base
        };
        if i == at {
            buf.set_style(Rect::new(x - 1, y, width as u16 + 2, 1), row);
            cursor.y = y;
        }
        // The value at the right edge, seven columns for a colour, with its
        // sample before it. The name has the rest.
        let typing = v.typing(&r.item);
        let value = match typing {
            Some((digits, _)) => format!("#{digits:_<6}"),
            None if r.value.is_empty() => "-".into(),
            None => r.value.clone(),
        };
        let from = right.saturating_sub((value.len() as u16).max(7)).max(x);
        let style = match typing {
            Some((_, true)) => row.add_modifier(Modifier::REVERSED),
            _ if r.value.is_empty() || r.value == "off" => row.add_modifier(Modifier::DIM),
            _ => row,
        };
        buf.set_stringn(from, y, &value, (right - from) as usize, style);
        if let Some((digits, _)) = typing {
            cursor.x = (from + 1 + digits.len() as u16).min(right);
        }
        let mut room = (from - x) as usize;
        if room > 6 && r.sample != Style::default() {
            room -= 3;
            let sample = if matches!(r.item, Item::Key(..)) { "Aa" } else { "  " };
            buf.set_string(from - 3, y, sample, r.sample);
        }
        let room = room.saturating_sub(1);
        let mut label = r.label.clone();
        if label.chars().count() > room {
            label = label.chars().take(room.saturating_sub(1)).chain(['…']).collect();
        }
        buf.set_stringn(x, y, label, room, row);
    }
    (ed.focus == Focus::Theme && ed.explore.is_none()).then_some(cursor)
}

/// Draws the plugins page: its name, then the plugins in effect, those that
/// don't work and those that are off. Returns where the cursor goes when it has
/// focus.
fn draw_plugins(buf: &mut Buffer, ed: &mut Editor, rect: Rect, side: Rule) -> Option<Position> {
    use crate::plugin_view::Part;
    let page = ed.plugin_lines();
    let t = &ed.theme;
    let base = t.base.patch(t.ui("filetree"));
    let title = base.patch(t.ui("filetree.title"));
    let dim = base.add_modifier(Modifier::DIM);
    let problem = base.patch(t.ui("message.error"));
    fill(buf, rect, base);
    let left = side == Rule::Left;
    let rule_x = if left { rect.x } else { rect.right() - 1 };
    for y in rect.top()..rect.bottom() {
        buf.set_string(rule_x, y, "│", base.patch(t.ui("filetree.border")));
    }
    let x = rect.x + u16::from(left) + 1;
    let width = rect.width.saturating_sub(3) as usize;
    let rows = rect.height.saturating_sub(1) as usize;
    if width < 4 || rows == 0 {
        return None;
    }
    buf.set_stringn(x, rect.y, "Plugins", width, title);

    // Wrapped to the panel, so that a reason can be read in full.
    let mut lines = Vec::new();
    for l in &page {
        let (indent, style) = match l.part {
            Part::Heading => (0, title),
            Part::Name => (0, base),
            Part::About | Part::Blank => (2, dim),
            Part::Problem => (2, problem),
        };
        if l.part == Part::Name {
            lines.push((l, indent, vec![(l.text.clone(), style)]));
            continue;
        }
        for w in crate::ide::wrap(vec![(l.text.clone(), style)], width - indent) {
            lines.push((l, indent, w));
        }
    }
    let v = &mut ed.plugin_view;
    let mine = |l: &crate::plugin_view::Line| l.plugin.as_ref() == Some(&v.selected);
    let first = lines.iter().position(|(l, ..)| mine(l)).unwrap_or(0);
    if std::mem::take(&mut v.follow) {
        // All of the plugin when it fits, its name in any case.
        let end = first + lines.iter().filter(|(l, ..)| mine(l)).count();
        v.top = v.top.max(end.saturating_sub(rows)).min(first);
        if first < rows && lines[..first].iter().all(|(l, ..)| l.plugin.is_none()) {
            v.top = 0; // The first plugin, with the headings above it.
        }
    }
    v.top = v.top.min(lines.len().saturating_sub(rows));
    v.lines = lines.iter().map(|(l, ..)| l.plugin.clone()).collect();
    for (i, (l, indent, line)) in lines.iter().enumerate().skip(v.top).take(rows) {
        let y = rect.y + 1 + (i - v.top) as u16;
        let mut at = x + *indent as u16;
        let end = x + width as u16;
        let chosen = i == first && l.part == Part::Name;
        for (text, style) in line {
            at = buf.set_stringn(at, y, text, end.saturating_sub(at) as usize, *style).0;
        }
        if l.part == Part::Name {
            let (word, on) = l.state;
            let from = end.saturating_sub(word.len() as u16);
            let style = match (on, word) {
                (true, _) => base.patch(t.ui("filetree.current")),
                (_, "off") => dim,
                _ => problem,
            };
            if from > at {
                buf.set_string(from, y, word, style);
            }
        }
        if chosen {
            let row = Rect::new(x - 1, y, width as u16 + 2, 1);
            buf.set_style(row, t.ui("filetree.selected"));
        }
    }
    let row = first.checked_sub(v.top).filter(|r| *r < rows).unwrap_or(0) as u16;
    (ed.focus == Focus::Plugins && ed.explore.is_none()).then_some(Position { x, y: rect.y + 1 + row })
}

/// `s`, or as much of it as fits `width` columns with an ellipsis.
fn cut(s: &str, width: usize) -> String {
    if UnicodeWidthStr::width(s) <= width {
        return s.to_string();
    }
    let mut out = String::new();
    for c in s.chars() {
        if UnicodeWidthStr::width(out.as_str()) + 2 > width {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// Draws the sessions page: one row each, the open one standing out, with `+` for
/// unsaved changes. Returns where the cursor goes when it has focus.
fn draw_sessions(buf: &mut Buffer, ed: &mut Editor, rect: Rect, side: Rule) -> Option<Position> {
    let list = ed.session_rows();
    let selected = ed.selected_session(&list);
    let t = &ed.theme;
    let base = t.base.patch(t.ui("filetree"));
    let dim = base.add_modifier(Modifier::DIM);
    fill(buf, rect, base);
    let left = side == Rule::Left;
    let rule_x = if left { rect.x } else { rect.right() - 1 };
    for y in rect.top()..rect.bottom() {
        buf.set_string(rule_x, y, "│", base.patch(t.ui("filetree.border")));
    }
    let x = rect.x + u16::from(left);
    let inner = rect.width - 1;
    let width = rect.width.saturating_sub(3) as usize;
    let rows = rect.height.saturating_sub(1) as usize;
    if width < 4 || rows == 0 {
        return None;
    }
    buf.set_stringn(x + 1, rect.y, "Sessions", width, base.patch(t.ui("filetree.title")));
    if list.is_empty() {
        buf.set_stringn(x + 1, rect.y + 1, cut("Sessions are off", width), width, dim);
    }
    let v = &mut ed.session_view;
    v.height = rows;
    v.top = v.top.max((selected + 1).saturating_sub(rows)).min(selected);
    v.top = v.top.min(list.len().saturating_sub(rows));
    let top = v.top;
    let focused = ed.focus == Focus::Sessions && ed.explore.is_none();
    for (i, info) in list.iter().enumerate().skip(top).take(rows) {
        let y = rect.y + 1 + (i - top) as u16;
        let current = ed.is_current(info);
        let style = if current {
            base.patch(t.ui("filetree.current"))
        } else if info.busy {
            dim
        } else {
            base
        };
        let mut state = String::new();
        if info.busy && !current {
            state += " in use";
        }
        if !info.unsaved.is_empty() {
            state += " +";
        }
        let room = width.saturating_sub(state.len());
        buf.set_stringn(x + 1, y, cut(&info.title(), room), room, style);
        buf.set_stringn(x + 1 + room as u16, y, &state, width - room, style);
        if i == selected && focused {
            buf.set_style(Rect::new(x, y, inner, 1), t.ui("filetree.selected"));
        }
    }
    focused.then_some(Position {
        x: x + 1,
        y: rect.y + 1 + (selected - top) as u16,
    })
}

/// Draws the Git page: the branch, then the changed files and the last commits.
/// Returns where the cursor goes when it has focus.
fn draw_git(buf: &mut Buffer, ed: &mut Editor, rect: Rect, side: Rule) -> Option<Position> {
    use crate::git_view::Row;
    let t = &ed.theme;
    let base = t.base.patch(t.ui("filetree"));
    let dim = base.add_modifier(Modifier::DIM);
    let title = base.patch(t.ui("filetree.title"));
    fill(buf, rect, base);
    let left = side == Rule::Left;
    let rule_x = if left { rect.x } else { rect.right() - 1 };
    for y in rect.top()..rect.bottom() {
        buf.set_string(rule_x, y, "│", base.patch(t.ui("filetree.border")));
    }
    let x = rect.x + u16::from(left);
    let width = rect.width.saturating_sub(3) as usize;
    let rows = rect.height.saturating_sub(ed.git_view.head()) as usize;
    if width < 4 || rows == 0 {
        return None;
    }
    let heading = ed
        .git_view
        .active
        .as_deref()
        .and_then(std::path::Path::file_name)
        .map_or_else(|| "Git".to_string(), |n| format!("Git · {}", n.to_string_lossy()));
    let mut end = buf.set_stringn(x + 1, rect.y, cut(&heading, width), width, title).0;
    ed.git_view.add_x = None;
    if ed.git_view.active.is_none() && width >= 10 {
        ed.git_view.add_x = Some(end + 2);
        end = buf.set_stringn(end + 2, rect.y, "+ Add", 5, base).0;
    }
    let hint = "? keys";
    let hint_x = (x + 1 + width as u16).saturating_sub(hint.len() as u16);
    // A box has it in its bottom border.
    if hint_x > end && ed.opts.dock {
        buf.set_string(hint_x, rect.y, hint, dim);
    }
    let head = ed.git_view.head();
    if let Some(s) = ed.git_view.status() {
        let mut branch = match s.branch.as_str() {
            "detached" => "not on a branch".to_string(),
            name => format!("Branch: {name}"),
        };
        if s.ahead > 0 {
            branch += &format!(" ↑{}", s.ahead);
        }
        if s.behind > 0 {
            branch += &format!(" ↓{}", s.behind);
        }
        buf.set_stringn(x + 1, rect.y + 1, cut(&branch, width), width, base);
    }
    let v = &mut ed.git_view;
    v.mark_x = x + width as u16;
    v.height = rows;
    v.top = v.top.max((v.selected + 1).saturating_sub(rows)).min(v.selected);
    v.top = v.top.min(v.rows.len().saturating_sub(rows));
    let (top, selected) = (v.top, v.selected);
    let focused = ed.focus == Focus::Git && ed.explore.is_none();
    for (i, row) in v.rows.iter().enumerate().skip(top).take(rows) {
        let y = rect.y + head + (i - top) as u16;
        // What comes first, and what follows it dimmed while there is room.
        let (first, style, then) = match row {
            Row::Title(text) => (text.to_string(), title, ""),
            Row::Note(text) => (text.clone(), dim, ""),
            Row::Repository(root) => {
                let active = Some(root) == v.active.as_ref();
                let marker = if active { "●" } else { "○" };
                let name = root.file_name().unwrap_or_default().to_string_lossy();
                let parent = root
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("");
                (format!("{marker} {name}"), if active { title } else { base }, parent)
            }
            Row::AddRepository => ("+ Add repository…".into(), dim, ""),
            Row::Push(to) => (format!("↑ Push to {to}"), base, ""),
            Row::Write(n) => {
                let files = if *n == 1 { "file" } else { "files" };
                (format!("✓ Commit {n} {files}…"), base, "")
            }
            Row::File(c) => {
                let (folder, name) = c.path.rsplit_once('/').unwrap_or(("", &c.path));
                let style = base.patch(t.ui(c.state.theme_key()));
                (format!("{} {name}", c.state.letter()), style, folder)
            }
            Row::Commit { id, title } => {
                let fold = if v.is_unfolded(id) { "▾" } else { "▸" };
                (format!("{fold} {id}"), dim, title.as_str())
            }
            Row::CommitFile(c) => {
                let (folder, name) = c.path.rsplit_once('/').unwrap_or(("", &c.path));
                let style = base.patch(t.ui(c.state.theme_key()));
                (format!("  {} {name}", c.state.letter()), style, folder)
            }
        };
        // What a click there does to it.
        let mark = match row {
            Row::File(c) if c.staged => "-",
            Row::Title("Staged") => "-",
            Row::File(_) | Row::Title("Changes") => "+",
            _ => "",
        };
        let width = if mark.is_empty() { width } else { width - 2 };
        buf.set_string(v.mark_x, y, mark, base);
        let end = buf.set_stringn(x + 1, y, cut(&first, width), width, style).0;
        let room = width.saturating_sub((end - x) as usize);
        if room > 1 && !then.is_empty() {
            let style = if matches!(row, Row::Commit { .. }) { base } else { dim };
            buf.set_stringn(end + 1, y, cut(then, room), room, style);
        }
        if i == selected && focused {
            buf.set_style(Rect::new(x, y, rect.width - 1, 1), t.ui("filetree.selected"));
        }
    }
    focused.then_some(Position {
        x: x + 1,
        y: rect.y + head + (selected - top) as u16,
    })
}

/// Draws a plugin's page: its name, then the rows the plugin gave. Returns where the
/// cursor goes when it has focus.
fn draw_page(buf: &mut Buffer, ed: &mut Editor, name: &str, rect: Rect, side: Rule) -> Option<Position> {
    let list = ed.page_rows();
    let t = &ed.theme;
    let base = t.base.patch(t.ui("filetree"));
    let dim = base.add_modifier(Modifier::DIM);
    let title = base.patch(t.ui("filetree.title"));
    fill(buf, rect, base);
    let left = side == Rule::Left;
    let rule_x = if left { rect.x } else { rect.right() - 1 };
    for y in rect.top()..rect.bottom() {
        buf.set_string(rule_x, y, "│", base.patch(t.ui("filetree.border")));
    }
    let x = rect.x + u16::from(left);
    let width = rect.width.saturating_sub(3) as usize;
    let rows = rect.height.saturating_sub(1) as usize;
    if width < 4 || rows == 0 {
        return None;
    }
    buf.set_stringn(x + 1, rect.y, cut(name, width), width, title);
    let v = &mut ed.page_view;
    v.height = rows;
    v.top = v.top.max((v.selected + 1).saturating_sub(rows)).min(v.selected);
    v.top = v.top.min(list.len().saturating_sub(rows));
    let (top, selected) = (v.top, v.selected);
    let focused = ed.focus == Focus::Page && ed.explore.is_none();
    for (i, row) in list.iter().enumerate().skip(top).take(rows) {
        let y = rect.y + 1 + (i - top) as u16;
        let style = match row.kind {
            RowKind::Item => base,
            RowKind::Current => base.patch(t.ui("filetree.current")),
            RowKind::Title => title,
            RowKind::Note => dim,
        };
        let detail = cut(&row.detail, width / 2);
        let taken = UnicodeWidthStr::width(detail.as_str());
        let room = width - taken - usize::from(taken > 0);
        buf.set_stringn(x + 1, y, cut(&row.text, room), room, style);
        buf.set_stringn(x + 1 + (width - taken) as u16, y, &detail, taken, dim);
        if i == selected && focused {
            buf.set_style(Rect::new(x, y, rect.width - 1, 1), t.ui("filetree.selected"));
        }
    }
    focused.then_some(Position {
        x: x + 1,
        y: rect.y + 1 + (selected - top) as u16,
    })
}

/// Draws a folder listing: its name on the top row, then `../`, folders and
/// files. Returns where the cursor goes when the listing has focus.
fn draw_listing(
    buf: &mut Buffer,
    t: &Theme,
    ex: &mut Explorer,
    rect: Rect,
    focused: bool,
    (current, git): (Option<&std::path::Path>, Option<&crate::git::Status>),
    side: Rule,
) -> Option<Position> {
    let base = if side != Rule::None {
        t.base.patch(t.ui("filetree"))
    } else {
        t.base
    };
    fill(buf, rect, base);
    // A rule between the tree and the file.
    let inner = if side != Rule::None && rect.width > 2 {
        let left = side == Rule::Left;
        let rule_x = if left { rect.x } else { rect.right() - 1 };
        let rule = base.patch(t.ui("filetree.border"));
        for y in rect.top()..rect.bottom() {
            buf.set_string(rule_x, y, "│", rule);
        }
        Rect {
            x: rect.x + u16::from(left),
            width: rect.width - 1,
            ..rect
        }
    } else {
        rect
    };
    if inner.height == 0 || inner.width < 2 {
        return None;
    }
    let width = inner.width as usize - 1;
    let title = ex.title();
    let title = if UnicodeWidthStr::width(title.as_str()) > width {
        // Keep the end of a long path: that's the folder's own name.
        let n = title.chars().count();
        format!("…{}", title.chars().skip(n + 1 - width.max(2)).collect::<String>())
    } else {
        title
    };
    buf.set_stringn(inner.x + 1, inner.y, &title, width, base.patch(t.ui("filetree.title")));
    let rows = inner.height as usize - 1;
    ex.scroll(rows);
    if let Some(err) = &ex.error {
        let style = base.patch(t.ui("message.error"));
        buf.set_stringn(inner.x + 1, inner.y + 1, cut(err, width), width, style);
    }
    let mut cursor = None;
    for (i, e) in ex.entries.iter().enumerate().skip(ex.top).take(rows) {
        let y = inner.y + 1 + (i - ex.top) as u16;
        let is_current = !e.dir && current.is_some_and(|c| c == ex.dir.join(&e.name));
        let mut style = if e.dir {
            base.patch(t.ui("filetree.directory"))
        } else if is_current {
            base.patch(t.ui("filetree.current"))
        } else {
            base
        };
        // Changed since the last commit: its colour, and a letter at the right edge.
        let state = git
            .filter(|_| e.name != "..")
            .and_then(|g| g.state_of(&ex.dir.join(&e.name)));
        if let Some(s) = state {
            style = style.patch(t.ui(s.theme_key()));
        }
        if i == ex.selected && focused {
            let sel = t.ui("filetree.selected");
            buf.set_style(Rect::new(inner.x, y, inner.width, 1), sel);
            style = style.patch(sel);
            cursor = Some(Position { x: inner.x + 1, y });
        }
        let name = if e.dir { format!("{}/", e.name) } else { e.name.clone() };
        let mut room = width;
        if let Some(s) = state.filter(|_| width > 6) {
            room -= 3;
            let mark = if e.dir { "•" } else { s.letter() };
            buf.set_string(inner.x + 1 + room as u16 + 1, y, mark, style);
        }
        buf.set_stringn(inner.x + 1, y, cut(&name, room), room, style);
    }
    cursor
}

/// The keymap helper, in columns along the bottom: after the leader key what each next
/// key does, and after `?` the keys of a listing or page.
fn draw_keymap_help(buf: &mut Buffer, ed: &mut Editor, area: Rect) {
    let listed = ed.listed_keys();
    if listed.is_none() {
        // Not to come back when the focus does.
        ed.keys_help = None;
    }
    let (head, hints, spot) = if let Some(hints) = ed.keymap_help() {
        let shown = |c| {
            if c == ' ' {
                "␣".to_string()
            } else {
                crate::keys::display(c)
            }
        };
        (ed.map_pending.chars().map(shown).collect(), hints, Spot::Cover)
    } else if let Some((name, keys)) = listed {
        let hint = |(k, does): (&str, &str)| (k.to_string(), does.to_string(), false);
        (name.to_string(), keys.into_iter().map(hint).collect(), Spot::Keys)
    } else {
        return;
    };
    let t = &ed.theme;
    let base = t.base.patch(t.ui("popup"));
    let key_style = base.patch(t.ui("keymap_help.key"));
    let group_style = base.patch(t.ui("keymap_help.group"));
    let sep_style = base.patch(t.ui("keymap_help.separator"));
    let cell = |(k, text, _): &(String, String, bool)| {
        UnicodeWidthStr::width(k.as_str()) + 3 + UnicodeWidthStr::width(text.as_str())
    };
    let inner_w = area.width.saturating_sub(4) as usize;
    let col_w = hints.iter().map(cell).max().unwrap_or(0).min(inner_w.max(1)) + 4;
    let cols = (inner_w / col_w).max(1);
    let rows = hints.len().div_ceil(cols);
    let height = (rows as u16 + 2).min(area.height);
    if height < 3 {
        return;
    }
    let rect = Rect::new(area.x, area.bottom() - height, area.width, height);
    ed.mouse.add_spot(rect, spot);
    fill(buf, rect, base);
    let rule = "─".repeat(rect.width as usize);
    buf.set_string(rect.x, rect.y, &rule, base.patch(t.ui("filetree.border")));
    buf.set_string(rect.x + 2, rect.y, format!(" {head} "), key_style);
    let room = height as usize - 1;
    let last = rows.saturating_sub(room);
    let mut top = 0;
    if let Some(h) = ed.keys_help.as_mut().filter(|_| spot == Spot::Keys) {
        h.last = last;
        h.top = h.top.min(last);
        top = h.top;
        let more = base.add_modifier(Modifier::DIM);
        if top > 0 {
            buf.set_string(rect.right() - 1, rect.y + 1, "↑", more);
        }
        if top < last {
            buf.set_string(rect.right() - 1, rect.bottom() - 1, "↓", more);
        }
    }
    for (i, h) in hints.iter().enumerate() {
        // Down each column first.
        let (col, row) = (i / rows, i % rows);
        let Some(row) = row.checked_sub(top).filter(|r| *r < room) else {
            continue;
        };
        let x = rect.x + 2 + (col * col_w) as u16;
        let y = rect.y + 1 + row as u16;
        let room = (rect.right().saturating_sub(x)) as usize;
        let after_key = buf.set_stringn(x, y, &h.0, room, key_style).0;
        let after_sep = buf
            .set_stringn(after_key + 1, y, "→", room.saturating_sub(2), sep_style)
            .0;
        let room = (rect.right().saturating_sub(after_sep + 1)) as usize;
        let style = if h.2 { group_style } else { base };
        buf.set_stringn(after_sep + 1, y, &h.1, room.min(col_w), style);
    }
}

/// Severity colours: `diagnostic.error` and so on.
fn severity_style(ed: &Editor, severity: u8) -> Style {
    let key = [
        "diagnostic.error",
        "diagnostic.warning",
        "diagnostic.info",
        "diagnostic.hint",
    ][(severity.clamp(1, 4) - 1) as usize];
    ed.theme.ui(key)
}

/// Popups by the cursor, the completion menu, and lists to choose from.
fn draw_overlays(buf: &mut Buffer, ed: &mut Editor, area: Rect, gutter: u16, cursor: Position) {
    let base = ed.popup_style();
    let below = area.bottom().saturating_sub(cursor.y + 1);
    let above = cursor.y.saturating_sub(area.y);

    if let Some(p) = &ed.ide.popup {
        let height = (p.lines.len().saturating_sub(p.scroll)).min(20) as u16;
        let width = p.lines.iter().map(line_width).max().unwrap_or(0) as u16 + 2;
        let width = width.min(area.width);
        // Signature help sits above the line being typed; the others below.
        let up = if p.kind == PopupKind::Signature {
            above >= height || above >= below
        } else {
            below < height && above > below
        };
        let room = if up { above } else { below };
        let mut h = height.min(room);
        let mut y = if up { cursor.y.saturating_sub(h) } else { cursor.y + 1 };
        let mut x = cursor.x.min(area.right().saturating_sub(width));
        // A plugin's popup too tall for the room by the cursor goes in the middle.
        if p.kind == PopupKind::Plugin && h < height {
            h = height.min(area.height.saturating_sub(2));
            y = area.y + (area.height - h) / 2;
            x = area.x + (area.width - width) / 2;
        }
        if h > 0 && width > 2 {
            let rect = Rect::new(x, y, width, h);
            draw_panel(buf, rect, &p.lines[p.scroll..], base);
            ed.mouse.add_spot(rect, Spot::Popup);
            if p.lines.len() > p.scroll + h as usize {
                buf.set_string(
                    rect.right() - 1,
                    rect.bottom() - 1,
                    "↓",
                    base.add_modifier(Modifier::DIM),
                );
            }
        }
    }

    if ed.ide.completion.as_ref().is_some_and(|m| m.start > ed.cursor) {
        // The word it completes is gone.
        ed.ide.completion = None;
    }
    if ed.ide.completion.as_ref().is_some_and(|m| !m.shown.is_empty()) {
        draw_completion(buf, ed, area, gutter, cursor, base);
    }

    if ed.ide.menu.is_some() {
        draw_picker(buf, ed, area, base);
    }
}

/// The picker box: half the screen each way, but at least this big when the
/// screen allows.
const PICKER_MIN_W: u16 = 70;
const PICKER_MIN_H: u16 = 12;

/// How wide and high a picker is in `area`.
fn picker_size(area: Rect) -> (u16, u16) {
    let width = (area.width / 2).max(PICKER_MIN_W).min(area.width);
    let height = (area.height / 2).max(PICKER_MIN_H).min(area.height);
    (width, height)
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let x = area.x + (area.width - width) / 2;
    let y = area.y + (area.height - height) / 2;
    Rect::new(x, y, width, height)
}

/// The picker: a rectangle with its title in the top border, its match count
/// at the top border's right and its keys in the bottom border. Inside, past a
/// column of padding on each side: a query line when it filters, the list, and
/// a preview pane beside it when it has previews and the screen is 120 columns
/// wide.
fn draw_picker(buf: &mut Buffer, ed: &mut Editor, mut area: Rect, base: Style) {
    let Some(menu) = &ed.ide.menu else { return };
    let question = menu.action.is_question();
    if question {
        // Over the panes too: beside them there may be no room for its words.
        area = ed.mouse.screen;
    }
    let wants_preview = area.width >= 120 && menu.preview;
    if !wants_preview || area.height < 3 {
        ed.ide.loader.clear();
    }
    let typing = menu.filter != Filter::None;
    let words = if question { menu.title.width() as u16 + 18 } else { 0 };
    let (width, mut height) = picker_size(area);
    let width = width.max(words).min(area.width);
    // A plain short list, like two references, gets a box its size.
    if !typing && !wants_preview {
        height = height.min(menu.shown.len() as u16 + 2).max(3);
    }
    if height < 3 || width < 20 {
        return;
    }
    let query_rows = u16::from(typing);
    let list_h = height.saturating_sub(2 + query_rows);
    if wants_preview {
        ed.refresh_picker_preview(list_h as usize);
    }
    if let Some(menu) = &mut ed.ide.menu {
        menu.scroll(list_h as usize);
    }
    let Some(menu) = &ed.ide.menu else { return };
    let t = &ed.theme;
    let border = base.patch(t.ui("picker.border"));
    let title_style = base.patch(t.ui("picker.title"));
    let Rect { x: x0, y: y0, .. } = centered(area, width, height);
    let right = x0 + width - 1;
    let bottom = y0 + height - 1;
    let line = "─".repeat(width as usize - 2);

    fill(buf, Rect::new(x0 + 1, y0 + 1, width - 2, height - 2), base);
    buf.set_string(x0, y0, format!("╭{line}╮"), border);
    buf.set_string(x0, bottom, format!("╰{line}╯"), border);
    for y in y0 + 1..bottom {
        buf.set_string(x0, y, "│", border);
        buf.set_string(right, y, "│", border);
    }
    // The title at the top border's left, cut to leave room for the count.
    let title: String = menu.title.chars().take(width.saturating_sub(16) as usize).collect();
    let title_end = buf
        .set_stringn(x0 + 2, y0, format!(" {title} "), usize::MAX, title_style)
        .0;
    let mut count = String::new();
    if typing {
        count = format!("{}/{}", menu.shown.len(), menu.items.len());
    }
    if !menu.marked.is_empty() {
        let sep = if count.is_empty() { "" } else { " · " };
        count = format!("{count}{sep}{} marked", menu.marked.len());
    }
    if !count.is_empty() {
        let text = format!(" {count} ");
        let x = right.saturating_sub(1 + text.width() as u16);
        if x > title_end + 1 {
            buf.set_string(x, y0, text, border);
        }
    }
    let mut keys = vec![if typing { "Ctrl-j/k" } else { "j/k" }];
    if menu.multi {
        keys.push("Tab marks");
    }
    keys.extend(["Enter", "Esc"]);
    let hint = format!(" {} ", keys.join(" · "));
    if (hint.width() as u16) + 4 < width {
        buf.set_string(x0 + 2, bottom, hint, border);
    }

    // One column of padding inside each side.
    let inner_x = x0 + 2;
    let inner_w = width.saturating_sub(4);
    let top = y0 + 1;
    if typing {
        let q = format!("> {}▏", menu.query);
        buf.set_stringn(inner_x, top, &q, inner_w as usize, base);
    }
    let list_top = top + query_rows;
    let list_w = if wants_preview { inner_w * 2 / 5 } else { inner_w };
    let visible = list_h as usize;
    let first = menu.top;
    let selected = base.patch(t.ui("menu.selected"));
    let detail = base.patch(t.ui("menu.detail"));
    let hit = t.ui("menu.match");
    let mark = base.patch(t.ui("menu.mark"));
    let lead: u16 = if menu.multi { 2 } else { 0 };
    let (lx, end) = (inner_x, inner_x + list_w);
    ed.mouse.add_spot(Rect::new(x0, y0, width, height), Spot::Picker);
    ed.mouse
        .add_spot(Rect::new(lx, list_top, list_w, list_h), Spot::PickerRows);
    for (row, (pos, (i, hits))) in menu.shown.iter().enumerate().skip(first).take(visible).enumerate() {
        let y = list_top + row as u16;
        let style = if pos == menu.selected { selected } else { base };
        buf.set_style(Rect::new(lx, y, list_w, 1), style);
        if menu.multi && menu.marked.contains(i) {
            buf.set_string(lx, y, "●", mark.patch(style));
        }
        let (label, extra) = &menu.items[*i];
        let mut x = lx + lead;
        for (col, c) in label.chars().enumerate() {
            if x >= end {
                break;
            }
            let st = if hits.contains(&col) { style.patch(hit) } else { style };
            x = buf.set_stringn(x, y, c.to_string(), (end - x) as usize, st).0;
        }
        let room = end.saturating_sub(x + 2) as usize;
        if room > 0 && !extra.is_empty() {
            let d = if pos == menu.selected { style } else { detail };
            buf.set_stringn(x + 2, y, extra, room, d);
        }
    }
    if let (true, Some((_, _, lines))) = (wants_preview, &ed.ide.preview) {
        // A column of space either side of the divider.
        for y in list_top..list_top + list_h {
            buf.set_string(end + 1, y, "│", border);
        }
        let pane = Rect::new(end + 2, list_top, inner_w.saturating_sub(list_w + 2), list_h);
        draw_panel(buf, pane, lines, base);
    }
}

/// Clears `rect` and paints it with `style`, so nothing beneath shows through.
fn fill(buf: &mut Buffer, rect: Rect, style: Style) {
    let rect = rect.intersection(buf.area);
    for y in rect.top()..rect.bottom() {
        for x in rect.left()..rect.right() {
            buf[(x, y)].reset();
        }
    }
    buf.set_style(rect, style);
}

fn line_width(l: &StyledLine) -> usize {
    l.iter().map(|(t, _)| t.width()).sum()
}

fn draw_panel(buf: &mut Buffer, rect: Rect, lines: &[StyledLine], base: Style) {
    fill(buf, rect, base);
    for (row, line) in lines.iter().take(rect.height as usize).enumerate() {
        let y = rect.y + row as u16;
        let mut x = rect.x + 1;
        for (text, style) in line {
            if x >= rect.right() {
                break;
            }
            x = buf.set_stringn(x, y, text, (rect.right() - x) as usize, *style).0;
        }
    }
}

fn draw_completion(buf: &mut Buffer, ed: &mut Editor, area: Rect, gutter: u16, cursor: Position, base: Style) {
    let Some(m) = &ed.ide.completion else { return };
    let rows = m.shown.len().min(10);
    let first = m.selected.saturating_sub(rows - 1);
    let items: Vec<_> = m.shown.iter().skip(first).take(rows).map(|i| &m.items[*i]).collect();
    let label_w = items.iter().map(|i| i.label.width()).max().unwrap_or(0).min(40);
    let kind_w = items.iter().map(|i| i.kind.width()).max().unwrap_or(0);
    let detail_w = items.iter().map(|i| i.detail.width()).max().unwrap_or(0).min(30);
    let width = (1 + label_w + 2 + kind_w + if detail_w > 0 { 2 + detail_w } else { 0 } + 1) as u16;
    let width = width.min(area.width);
    let start_col = ed.display_col(ed.doc.line_of(m.start), ed.col_of(m.start));
    let x = (area.x + gutter + ed.on_screen(m.start, start_col).1 as u16)
        .saturating_sub(1)
        .min(area.right().saturating_sub(width));
    let below = area.bottom().saturating_sub(cursor.y + 1);
    let above = cursor.y.saturating_sub(area.y);
    let up = (below as usize) < rows && above > below;
    let h = (rows as u16).min(if up { above } else { below });
    if h == 0 {
        return;
    }
    let y = if up { cursor.y - h } else { cursor.y + 1 };
    let rect = Rect::new(x, y, width, h);
    ed.mouse.add_spot(rect, Spot::Completion { first });
    fill(buf, rect, base);
    let selected = base.patch(ed.theme.ui("menu.selected"));
    // Kind and detail take their colour from the theme, the row's background stays.
    let kind_fg = ed.theme.ui("menu.kind").fg;
    let detail_fg = ed.theme.ui("menu.detail").fg;
    let tint = |s: Style, fg: Option<ratatui_core::style::Color>| match fg {
        Some(c) => s.fg(c),
        None => s,
    };
    for (row, item) in items.iter().take(h as usize).enumerate() {
        let yy = y + row as u16;
        let is_sel = first + row == m.selected;
        let style = if is_sel { selected } else { base };
        buf.set_style(Rect::new(x, yy, width, 1), style);
        let mut label_style = style;
        if item.deprecated {
            label_style = label_style.add_modifier(Modifier::CROSSED_OUT);
        }
        buf.set_stringn(x + 1, yy, &item.label, label_w, label_style);
        let kx = x + 1 + label_w as u16 + 2;
        if kx < rect.right() {
            buf.set_stringn(kx, yy, item.kind, (rect.right() - kx) as usize, tint(style, kind_fg));
        }
        let dx = kx + kind_w as u16 + 2;
        if detail_w > 0 && dx < rect.right() {
            buf.set_stringn(
                dx,
                yy,
                &item.detail,
                (rect.right() - dx) as usize,
                tint(style, detail_fg),
            );
        }
    }
    // Documentation beside the menu: right of it, or left when there's no room.
    let pane_w = 60.min(area.width.saturating_sub(width + 2) as usize);
    if pane_w < 20 {
        return;
    }
    let Some(docs) = ed.completion_docs(pane_w - 2) else {
        return;
    };
    let dh = (docs.len() as u16)
        .min(16)
        .min(if up { y + h - area.y } else { area.bottom() - y });
    let dw = (docs.iter().map(line_width).max().unwrap_or(0) + 2).min(pane_w) as u16;
    let right = rect.right() + 1;
    let dx = if right + dw <= area.right() {
        right
    } else {
        rect.x.saturating_sub(dw + 1)
    };
    let dy = if up { (y + h).saturating_sub(dh) } else { y };
    let docs_rect = Rect::new(dx, dy, dw, dh);
    ed.mouse.add_spot(docs_rect, Spot::Cover);
    draw_panel(buf, docs_rect, &docs, base);
}

/// The colour of a line that differs. A theme without one of its own has the text in
/// the colour of the signs for changes.
fn diff_style(t: &Theme, kind: Kind) -> Option<Style> {
    let (key, sign) = match kind {
        Kind::Added => ("diff.added", "sign.added"),
        Kind::Changed => ("diff.changed", "sign.changed"),
        Kind::Removed => ("diff.removed", "sign.removed"),
        _ => return None,
    };
    Some(Some(t.ui(key)).filter(|s| *s != Style::default()).unwrap_or(t.ui(sign)))
}

/// Plugins' signs by line: text and style, in plugin order.
type LineSigns = BTreeMap<usize, Vec<(String, Style)>>;

fn plugin_signs(ed: &Editor) -> LineSigns {
    let mut map = LineSigns::new();
    for d in ed.doc.decorations.values() {
        for (pos, text, style, _) in &d.signs {
            let line = ed.doc.line_of((*pos).min(ed.doc.text.len_chars()));
            let style = ed.theme.base.patch(ed.theme.named(style));
            map.entry(line).or_default().push((text.clone(), style));
        }
    }
    map
}

/// Signs side by side: two slots while any line has two, else one.
fn sign_slots(ed: &Editor, plugin: &LineSigns) -> u16 {
    let diag_on = |line: usize| {
        let ls = ed.doc.line_start(line);
        let le = ls + ed.doc.line_len(line);
        ed.doc
            .diagnostics
            .iter()
            .any(|d| d.start <= le && d.end.max(d.start + 1) > ls)
    };
    let two = plugin
        .iter()
        .any(|(line, s)| s.len() >= 2 || (!ed.doc.diagnostics.is_empty() && diag_on(*line)));
    if two { 2 } else { 1 }
}

/// What plugins draw on the lines in view: highlights as char ranges, and
/// virtual text by line.
fn plugin_spans(ed: &Editor, rows: usize) -> (Vec<(usize, usize, Style)>, LineSigns) {
    let first = ed.doc.line_start(ed.view.top.min(ed.doc.len_lines() - 1));
    let last_line = (ed.view.top + rows).min(ed.doc.len_lines());
    let end = ed.doc.text.line_to_char(last_line);
    let mut spans = Vec::new();
    let mut virt = LineSigns::new();
    for d in ed.doc.decorations.values() {
        for (from, to, style) in &d.highlights {
            if *from < end && *to > first {
                spans.push((*from, *to, ed.theme.named(style)));
            }
        }
        for (pos, text, style) in &d.virtual_text {
            if *pos >= first && *pos <= end {
                let line = ed.doc.line_of((*pos).min(ed.doc.text.len_chars()));
                virt.entry(line)
                    .or_default()
                    .push((text.clone(), ed.theme.named(style)));
            }
        }
    }
    (spans, virt)
}

/// Char ranges in a line.
type Matches = Vec<(usize, usize)>;

/// Which line goes on each row, and whether one of them has the cursor.
struct Shown<'a> {
    rows: &'a [RowLine],
    /// The part of the line on each row, when lines wrap.
    pieces: &'a [Piece],
    cursor: bool,
}

fn draw_text(
    buf: &mut Buffer,
    ed: &Editor,
    area: Rect,
    (gutter, signs): (u16, u16),
    plugin_signs: &LineSigns,
    hl: Option<&Highlights>,
    shown: &Shown,
) {
    let (spans, virtual_text) = plugin_spans(ed, area.height as usize);
    let t = &ed.theme;
    let current = if shown.cursor { ed.line() } else { usize::MAX };
    let number = t.ui("linenr");
    let current_number = t.ui("linenr.current");
    let filler = t.ui("nontext");
    let cursorline = t.ui("cursorline");
    let selected = t.ui("selection");
    let found = t.ui("search");
    let found_now = t.ui("search.current");
    // A theme without its own `substitute` style marks it like the current match.
    let substituted = Some(t.ui("substitute"))
        .filter(|s| *s != Style::default())
        .unwrap_or(found_now);
    let width = area.width.saturating_sub(gutter) as usize;
    let selection = match ed.mode {
        Mode::Visual(kind) => Some(ed.visual_region(kind)),
        _ => ed.selection().map(|(s, e)| Region::Chars(s, e)),
    };
    let (carets, mut selections) = if shown.cursor {
        ed.carets_shown()
    } else {
        Default::default()
    };
    selections.extend(selection);
    // While one is picked the others are fainter.
    let caret_key = if ed.choosing() { "selection" } else { "cursor.other" };
    // A theme without its own style for them has them in reverse, like the terminal's.
    let caret = Some(t.ui(caret_key))
        .filter(|s| *s != Style::default())
        .unwrap_or(Style::new().add_modifier(Modifier::REVERSED));
    // While a `:s` is previewed, only what it changes is marked.
    let search = match (&ed.search, ed.hl_search && ed.opts.hlsearch && ed.sub_spans.is_empty()) {
        (Some((p, _)), true) => ed.compile(p, true).ok().map(|re| re.quick()),
        _ => None,
    };

    // The rows of a wrapped line have the same matches.
    let mut read: Option<(usize, Matches)> = None;
    for (i, (y, (line, kind))) in (area.top()..area.bottom()).zip(shown.rows).enumerate() {
        let piece = shown.pieces.get(i);
        let first = piece.is_none_or(|p| p.start == 0);
        let Some(line) = *line else {
            if *kind == Kind::Filler {
                let none = "╱".repeat(area.width as usize);
                buf.set_string(area.x, y, none, t.base.patch(t.ui("diff.filler")));
            } else {
                buf.set_string(area.x, y, "~", t.base.patch(filler));
            }
            continue;
        };
        let differs = diff_style(t, *kind);
        if let Some(s) = differs {
            buf.set_style(Rect::new(area.x + gutter, y, width as u16, 1), s);
        }
        let on_cursor_line = line == current && ed.opts.cursorline && differs.is_none();
        if on_cursor_line {
            buf.set_style(Rect::new(area.x + gutter, y, width as u16, 1), cursorline);
        }
        let ls = ed.doc.line_start(line);
        let le = ls + ed.doc.line_len(line);
        // Diagnostics touching this line: the worst gets the sign.
        let diags: Vec<&crate::document::Diagnostic> = ed
            .doc
            .diagnostics
            .iter()
            .filter(|d| d.start <= le && d.end.max(d.start + 1) > ls)
            .collect();
        let underlined: Vec<(usize, usize, u8)> = diags
            .iter()
            .map(|d| {
                let (s, e) = d.shown(&ed.doc);
                (s, e, d.severity)
            })
            .collect();
        if signs > 0 && first {
            // The diagnostic's sign first, then plugins' in order, two columns each.
            let mut x = area.x;
            if let Some(worst) = diags.iter().map(|d| d.severity).min() {
                let sign = ["E", "W", "I", "H"][(worst - 1) as usize];
                let fg = severity_style(ed, worst).fg;
                let style = match fg {
                    Some(c) => t.base.fg(c),
                    None => t.base,
                };
                buf.set_string(x, y, sign, style);
                x += 2;
            }
            for (text, style) in plugin_signs.get(&line).into_iter().flatten() {
                if x + 2 > area.x + signs {
                    break;
                }
                buf.set_stringn(x, y, text, 2, *style);
                x += 2;
            }
        }
        let line_spans: Vec<&(usize, usize, Style)> = spans.iter().filter(|(f, to, _)| *f <= le && *to > ls).collect();
        if gutter > signs && first {
            // Absolute number on the cursor line, relative elsewhere (number + relativenumber).
            let (n, style) = if line == current || !ed.opts.relativenumber {
                (line + 1, if line == current { current_number } else { number })
            } else {
                (line.abs_diff(current), number)
            };
            let label = format!("{n:>w$} ", w = (gutter - signs) as usize - 1);
            buf.set_string(area.x + signs, y, label, t.base.patch(style));
        }
        let underline_at = |c: usize| -> Option<Style> {
            let pos = ls + c;
            let severity = underlined
                .iter()
                .filter(|(s, e, _)| pos >= *s && pos < *e)
                .map(|u| u.2)
                .min()?;
            let s = severity_style(ed, severity);
            let color = s.underline_color.or(s.fg)?;
            Some(Style::new().add_modifier(Modifier::UNDERLINED).underline_color(color))
        };
        let (_, matches) = match read.take().filter(|r| r.0 == line) {
            Some(same) => read.insert(same),
            None => {
                // One that began on a line before goes on from the start of this one.
                let mut matches = search.as_ref().map(|re| ed.matches_on(re, line)).unwrap_or_default();
                for m in &mut matches {
                    *m = (m.0.saturating_sub(ls), m.1 - ls);
                }
                read.insert((line, matches))
            }
        };
        let in_match = |c: usize| matches.iter().any(|(s, e)| c >= *s && c < (*e).max(s + 1));
        let in_inc = |c: usize| ed.inc_match.is_some_and(|(s, e)| ls + c >= s && ls + c < e.max(s + 1));
        let in_sub = |c: usize| {
            let pos = ls + c;
            let i = ed.sub_spans.partition_point(|s| s.1 <= pos);
            ed.sub_spans.get(i).is_some_and(|s| s.0 <= pos)
        };
        let in_region = |r: &Region, c: usize, vcol: usize| match *r {
            Region::Chars(s, e) => ls + c >= s && ls + c < e,
            Region::Lines(a, b) => line >= a && line <= b,
            Region::Block {
                first,
                last,
                left,
                right,
                to_end,
            } => line >= first && line <= last && vcol >= left && (to_end || vcol < right),
        };
        let in_selection = |c: usize, vcol: usize| selections.iter().any(|r| in_region(r, c, vcol));
        let line_base = if on_cursor_line {
            t.base.patch(cursorline)
        } else {
            t.base.patch(differs.unwrap_or_default())
        };
        // The columns of the line that are shown, and where on screen they start.
        let (left, right, x0) = match piece {
            Some(p) => (p.from, p.from + width - p.indent, area.x + gutter + p.indent as u16),
            None => (ed.view.left, ed.view.left + width, area.x + gutter),
        };
        // Start at the wrapped row directly. Include the newline on the last
        // row so it can still be selected or highlighted.
        let text = ed.doc.text.line(line);
        let (start, mut col) = match piece {
            Some(p) => (p.start, p.from),
            None if left > 0 => ed.display_prefix(line, le - ls, left),
            None => (0, 0),
        };
        let end = piece.filter(|p| !p.last).map_or(text.len_chars(), |p| p.end);
        let mut text_end = col;
        let mut cut = false;
        for (i, c) in (start..end).zip(text.chars_at(start)) {
            if col >= right {
                cut = true;
                break;
            }
            let end = col + char_width(c, col, ed.opts.tabstop);
            if c != '\n' {
                text_end = end;
            }
            if end <= left {
                col = end;
                continue;
            }
            let mut style = line_base;
            let mut marked = false;
            if let Some(h) = hl {
                style = style.patch(h.get(line, i));
            }
            if !diags.is_empty() {
                if let Some(u) = underline_at(i) {
                    style = style.patch(u);
                }
            }
            for (from, to, s) in &line_spans {
                if ls + i >= *from && ls + i < *to {
                    style = style.patch(*s);
                }
            }
            if in_inc(i) {
                style = style.patch(found_now);
                marked = true;
            } else if in_sub(i) {
                style = style.patch(substituted);
                marked = true;
            } else if in_match(i) {
                style = style.patch(found);
                marked = true;
            }
            if in_selection(i, col) {
                style = style.patch(selected);
                marked = true;
            }
            // The end-of-line cell only shows when selected or matched.
            if c != '\n' || marked {
                let x = x0 + (col.max(left) - left) as u16;
                let mut utf8 = [0; 4];
                let special;
                let text: &str = if col < left || end > right || c == '\t' || c == '\n' {
                    // Cut by an edge of the view, a tab, or the end of line: spaces.
                    special = " ".repeat(end.min(right) - col.max(left));
                    &special
                } else if c.is_control() {
                    special = format!("^{}", char::from_u32((c as u32) ^ 0x40).unwrap_or('?'));
                    &special
                } else {
                    c.encode_utf8(&mut utf8)
                };
                buf.set_stringn(x, y, text, right - col.max(left), style);
            }
            col = end;
        }
        for p in carets.iter().filter(|p| (ls..=le).contains(*p)) {
            let at = ed.display_col(line, p - ls);
            let here = piece.is_none_or(|q| q.last || p - ls < q.end);
            if here && (left..right).contains(&at) {
                let x = x0 + (at - left) as u16;
                buf.set_style(Rect::new(x, y, 1, 1), caret);
            }
        }
        // Virtual text: two columns past the line's end, cut at the edge.
        let ends = piece.is_none_or(|p| p.last);
        if let (false, true, Some(pieces)) = (cut, ends, virtual_text.get(&line)) {
            let mut at = text_end + 2;
            for (text, style) in pieces {
                if at < left || at >= right {
                    break;
                }
                let x = x0 + (at - left) as u16;
                let next = buf.set_stringn(x, y, text, right - at, line_base.patch(*style)).0;
                at = (next - x0) as usize + left + 2;
            }
        }
    }
}

/// The completions Tab steps through, in place of the status line; the one
/// shown on the command line is marked.
fn draw_wild(buf: &mut Buffer, ed: &Editor, wild: &crate::cmdline::Wild, area: Rect) {
    let t = &ed.theme;
    let base = t.base.patch(t.ui("statusline"));
    let current = base.patch(t.ui("selection")).add_modifier(Modifier::BOLD);
    buf.set_style(area, base);
    let width = area.width as usize;
    // Item spans on one long row, then a window of it that holds the current one.
    let mut spans = Vec::new();
    let mut x = 0;
    for item in &wild.items {
        let w = item.chars().count();
        spans.push((x, w));
        x += w + 2;
    }
    let room = width.saturating_sub(4);
    let cur = wild.index.unwrap_or(0);
    let mut left = 0;
    if let Some(&(sx, sw)) = spans.get(cur) {
        if sx + sw > room {
            left = sx + sw - room;
        }
    }
    let lead = if left > 0 { 2 } else { 0 };
    if left > 0 {
        buf.set_string(area.x, area.y, "< ", base);
    }
    for (i, item) in wild.items.iter().enumerate() {
        let (sx, w) = spans[i];
        if sx < left || sx + w > left + room {
            continue;
        }
        let style = if wild.index == Some(i) { current } else { base };
        buf.set_string(area.x + (lead + sx - left) as u16, area.y, item, style);
    }
    if x.saturating_sub(2) > left + room {
        buf.set_string(area.right().saturating_sub(2), area.y, " >", base);
    }
}

/// With `cursor_bar`, the cursors are counted there and only the mode is here.
fn draw_status(buf: &mut Buffer, ed: &Editor, area: Rect, cursor_bar: bool) {
    if let Some(wild) = ed.wild.as_ref().filter(|w| w.items.len() > 1) {
        return draw_wild(buf, ed, wild, area);
    }
    let t = &ed.theme;
    let mode_key = match ed.mode {
        _ if ed.choosing() => "statusline.command",
        Mode::Normal => "statusline.normal",
        Mode::Insert => "statusline.insert",
        Mode::Replace => "statusline.replace",
        Mode::Visual(_) => "statusline.visual",
        Mode::CmdLine { .. } => "statusline.command",
    };
    let base = t.base.patch(t.ui("statusline"));
    buf.set_style(area, base);
    let label = match ed.mode {
        _ if ed.resizing => "RESIZE",
        _ if ed.active_pane() == Some(Pane::Terminal) => "TERMINAL",
        _ if ed.active_pane() == Some(Pane::Agent) => "AGENT",
        Mode::Insert if ed.gui() => "EDIT",
        _ => ed.mode.label(),
    };
    let mode = match ed.cursor_count() {
        1 => format!(" {label} "),
        _ if cursor_bar && ed.choosing() => " CARET ".to_string(),
        _ if cursor_bar => format!(" {label} "),
        n if ed.choosing() => format!(" CARET {} of {n} ", ed.cursor_number()),
        n => format!(" {label}  {n} cursors "),
    };
    let after_mode = buf
        .set_stringn(area.x, area.y, &mode, area.width as usize, base.patch(t.ui(mode_key)))
        .0;
    let lang = ed.language.as_deref().unwrap_or("");
    let pos = format!(" {lang}  {}:{} ", ed.line() + 1, ed.col() + 1);
    let mut pos_x = area.right().saturating_sub(pos.chars().count() as u16);
    buf.set_string(pos_x, area.y, &pos, base);

    // Diagnostic counts: E2 W1.
    let mut counts = [0usize; 4];
    for d in &ed.doc.diagnostics {
        counts[(d.severity.clamp(1, 4) - 1) as usize] += 1;
    }
    for sev in (1..=4u8).rev() {
        let n = counts[(sev - 1) as usize];
        if n == 0 {
            continue;
        }
        let text = format!(" {}{n}", ["E", "W", "I", "H"][(sev - 1) as usize]);
        pos_x = pos_x.saturating_sub(text.chars().count() as u16);
        let style = match severity_style(ed, sev).fg {
            Some(c) => base.fg(c),
            None => base,
        };
        buf.set_string(pos_x, area.y, &text, style);
    }
    if let Some(status) = ed.lsp_status() {
        let room = (pos_x.saturating_sub(area.x) / 2) as usize;
        let text: String = status.chars().take(room.saturating_sub(2)).collect();
        if !text.is_empty() {
            pos_x = pos_x.saturating_sub(text.chars().count() as u16 + 2);
            buf.set_string(pos_x + 1, area.y, &text, base.add_modifier(Modifier::DIM));
        }
    }
    // Each plugin's status() text, the first plugin leftmost.
    for status in ed.plugins.status.iter().rev() {
        let room = (pos_x.saturating_sub(area.x) / 2) as usize;
        let text: String = status.chars().take(room.saturating_sub(2)).collect();
        if text.is_empty() {
            break;
        }
        pos_x = pos_x.saturating_sub(text.chars().count() as u16 + 2);
        buf.set_string(pos_x + 1, area.y, &text, base);
    }

    if let Some(count) = ed.match_count() {
        let text = format!(" {count} ");
        let width = text.chars().count() as u16;
        // The file's name needs the room more.
        if pos_x.saturating_sub(area.x) > 2 * width + 20 {
            pos_x -= width;
            buf.set_string(pos_x, area.y, &text, base);
        }
    }

    // Keys typed so far: a binding in progress, then a command in progress.
    let shown = |c: char| {
        if c == ' ' {
            "␣".to_string()
        } else {
            crate::keys::display(c)
        }
    };
    let keys: String = ed.map_pending.chars().chain(ed.pending.chars()).map(shown).collect();
    let keys_x = pos_x.saturating_sub(keys.chars().count() as u16 + 1);
    let right_edge = if keys.is_empty() {
        pos_x
    } else {
        buf.set_string(keys_x, area.y, &keys, base.patch(t.ui("statusline.pending")));
        keys_x
    };

    // The name gets what is left, cut from the left so the file's own name stays visible.
    // A previewed `:s` is not a change yet.
    let changed = ed
        .sub_preview
        .as_ref()
        .map_or_else(|| ed.doc.is_modified(), |p| p.modified);
    let modified = if changed { " [+]" } else { "" };
    let listing = ed
        .explore
        .as_ref()
        .or(ed.tree.as_ref().filter(|_| ed.focus == Focus::Tree));
    let name = match listing {
        Some(ex) => ex.title(),
        None => format!("{}{modified}", ed.doc.display_name()),
    };
    let room = right_edge.saturating_sub(after_mode + 2) as usize;
    let count = name.chars().count();
    let shown = if count > room && room > 1 {
        format!("<{}", name.chars().skip(count - room + 1).collect::<String>())
    } else {
        name
    };
    buf.set_stringn(after_mode + 1, area.y, shown, room, base);
}

/// Draws the command line; returns the cursor position while typing a command.
fn draw_command_line(buf: &mut Buffer, ed: &Editor, area: Rect) -> Option<Position> {
    let t = &ed.theme;
    let mode_style = t.base.patch(t.ui("mode"));
    match (&ed.mode, &ed.message) {
        (Mode::CmdLine { kind, text }, _) => {
            let line = format!("{kind}{text}");
            let end = buf.set_stringn(area.x, area.y, &line, area.width as usize, t.base).0;
            return Some(Position {
                x: end.min(area.right() - 1),
                y: area.y,
            });
        }
        (_, Some(msg)) => {
            let style = if msg.error {
                t.base.patch(t.ui("message.error"))
            } else {
                t.base
            };
            buf.set_stringn(area.x, area.y, &msg.text, area.width as usize, style);
        }
        (mode, None) => {
            let label = match mode {
                Mode::Insert => "-- INSERT --",
                Mode::Replace => "-- REPLACE --",
                Mode::Visual(VisualKind::Char) => "-- VISUAL --",
                Mode::Visual(VisualKind::Line) => "-- VISUAL LINE --",
                Mode::Visual(VisualKind::Block) => "-- VISUAL BLOCK --",
                _ => "",
            };
            let x = buf
                .set_stringn(area.x, area.y, label, area.width as usize, mode_style)
                .0;
            if let Some((r, _)) = &ed.recording {
                let gap = if label.is_empty() { 0 } else { 1 };
                buf.set_stringn(
                    x + gap,
                    area.y,
                    format!("recording @{r}"),
                    area.width as usize,
                    mode_style,
                );
            }
        }
    }
    None
}
