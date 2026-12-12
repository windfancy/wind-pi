//! Rendering for the TUI: title, transcript, input line, and status bar.

use ratatui::Frame;

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::tui::app::{App, PickItem, PickMode};
use wind_pi_base::profiles::compact_tokens;
use wind_pi_base::settings::{Group, SettingKey};
use wind_pi_base::tools::ApprovalRequest;

const PROMPT_PREFIX: &str = "> ";

/// Draws one frame.
pub fn render(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    if area.width < 24 || area.height < 10 {
        frame.render_widget(Paragraph::new("terminal too small"), area);
        return;
    }
    let input_height = (app.input.line_count().clamp(1, 8) + 2) as u16;
    let reserved = 1 + 3 + input_height + 2;
    let completion_height = app
        .completion
        .as_ref()
        .map_or(0, |completion| completion.items.len().min(8) as u16)
        .min(area.height.saturating_sub(reserved));
    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(completion_height),
        Constraint::Length(input_height),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(area);

    render_title(frame, app, chunks[0]);
    render_messages(frame, app, chunks[1]);
    if completion_height > 0 {
        render_completion(frame, app, chunks[2]);
    }
    render_input(frame, app, chunks[3]);
    render_footer(frame, app, chunks[4]);
    render_status(frame, app, chunks[5]);
    if app.settings_open {
        render_settings(frame, app);
    }
    if let Some(state) = &app.resume {
        render_resume(frame, state, &app.theme);
    }
    if let Some(request) = app.approvals.front() {
        render_approval(
            frame,
            request,
            app.approvals.len(),
            app.ceiling_confirm,
            &app.theme,
        );
    }
    if let Some(pending) = &app.question {
        render_question(frame, pending, &app.theme);
    }
    if app.model_picker.is_some() {
        render_model_picker(frame, app);
    }
    if let Some(tree) = &app.tree {
        render_tree(frame, tree, &app.theme);
    }
}

fn render_title(frame: &mut Frame, app: &App, area: Rect) {
    let mut spans = vec![Span::styled(
        format!(" wind-pi {} ", env!("CARGO_PKG_VERSION")),
        Style::new()
            .fg(Color::Black)
            .bg(app.theme.accent)
            .add_modifier(Modifier::BOLD),
    )];
    if let Some(name) = &app.session_name {
        spans.push(Span::styled(
            format!("  [{name}]"),
            Style::new().fg(app.theme.accent),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Draws the transcript, following the bottom unless the user scrolled up.
fn render_messages(frame: &mut Frame, app: &mut App, area: Rect) {
    frame.render_widget(Clear, area);
    // Once the transcript overflows, keep the last column for the scrollbar so
    // wrapped text is not hidden behind it. Both measurements come from the
    // cached count: wrapping the whole transcript per frame is what made long
    // sessions unresponsive.
    let narrowed = Rect {
        width: area.width.saturating_sub(1),
        ..area
    };
    let narrow_count = app.transcript_line_count(narrowed.width);
    let overflows = area.width > 1 && narrow_count > area.height as usize;
    let text_area = if overflows { narrowed } else { area };
    let total = if overflows {
        narrow_count
    } else {
        app.transcript_line_count(text_area.width)
    } as u16;
    let paragraph = Paragraph::new(app.lines().to_vec()).wrap(Wrap { trim: false });
    let max_scroll = total.saturating_sub(area.height);
    // Keep the scroll state pinned to the bottom while following, so the first
    // PageUp moves up from the last line instead of jumping to the top.
    if app.follow {
        app.scroll = max_scroll;
    }
    let scroll = if app.follow {
        max_scroll
    } else {
        app.scroll.min(max_scroll)
    };
    if !app.follow && app.scroll >= max_scroll {
        app.follow = true;
        app.scroll = max_scroll;
    }
    frame.render_widget(paragraph.scroll((scroll, 0)), text_area);
    if overflows {
        render_scrollbar(frame, app, area, max_scroll, scroll);
    }
}

/// A one-column scrollbar on the right edge of the transcript.
fn render_scrollbar(frame: &mut Frame, app: &App, area: Rect, max_scroll: u16, scroll: u16) {
    let bar_area = Rect {
        x: area.x + area.width.saturating_sub(1),
        width: 1,
        ..area
    };
    // One scroll position per top line, plus the viewport, so the thumb keeps
    // the right proportion on long transcripts.
    let mut state = ScrollbarState::new(max_scroll as usize + 1)
        .position(scroll as usize)
        .viewport_content_length(area.height as usize);
    let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(Some("│"))
        .thumb_symbol("█")
        .track_style(Style::new().fg(app.theme.dim))
        .thumb_style(Style::new().fg(app.theme.accent));
    frame.render_stateful_widget(bar, bar_area, &mut state);
}

fn render_completion(frame: &mut Frame, app: &App, area: Rect) {
    let Some(completion) = &app.completion else {
        return;
    };
    let visible = completion.items.len().min(area.height as usize);
    let start = completion.index.saturating_sub(visible.saturating_sub(1));
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (offset, item) in completion
        .items
        .iter()
        .skip(start)
        .take(visible)
        .enumerate()
    {
        let index = start + offset;
        let style = if index == completion.index {
            Style::new().fg(Color::Black).bg(app.theme.accent)
        } else {
            Style::new().fg(app.theme.dim)
        };
        lines.push(Line::styled(format!(" {item}"), style));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_input(frame: &mut Frame, app: &App, area: Rect) {
    // While a panel owns the keyboard the prompt takes no input at all, so the
    // box says so: a live-looking prompt that silently drops every keystroke is
    // indistinguishable from a broken interface.
    let (title, border_style) = if app.panel_open() {
        (" prompt (panel open) ", Style::new().fg(app.theme.dim))
    } else if app.running {
        (" prompt ", Style::new().fg(app.theme.dim))
    } else {
        (" prompt ", Style::new().fg(app.theme.accent))
    };
    let block = Block::bordered().title(title).border_style(border_style);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let (cursor_line, cursor_column) = app.input.cursor();
    let visible_lines = inner.height as usize;
    let start = cursor_line.saturating_sub(visible_lines.saturating_sub(1));
    let prefix_width = PROMPT_PREFIX.len() as u16;
    let width = inner.width.saturating_sub(prefix_width) as usize;

    let mut lines: Vec<Line<'static>> = Vec::new();
    for line_index in start..start + visible_lines {
        if line_index >= app.input.line_count() {
            break;
        }
        let characters: Vec<char> = app.input.line(line_index).chars().collect();
        let scroll = if line_index == cursor_line {
            scroll_start(&characters, cursor_column, width)
        } else {
            0
        };
        let visible = window_text(&characters, scroll, width);
        let prefix = if line_index == 0 { PROMPT_PREFIX } else { "  " };
        lines.push(Line::from(vec![
            Span::styled(prefix.to_string(), Style::new().fg(app.theme.dim)),
            Span::raw(visible),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);

    let cursor_screen_line = cursor_line.saturating_sub(start);
    let characters: Vec<char> = app.input.line(cursor_line).chars().collect();
    let column = cursor_column.min(characters.len());
    let scroll = scroll_start(&characters, column, width).min(column);
    let before: String = characters
        .get(scroll..column)
        .unwrap_or_default()
        .iter()
        .collect();
    let cursor_x = inner.x + prefix_width + UnicodeWidthStr::width(before.as_str()) as u16;
    let cursor_y = inner.y + cursor_screen_line as u16;
    frame.set_cursor_position((
        cursor_x.min(inner.right().saturating_sub(1)),
        cursor_y.min(inner.bottom().saturating_sub(1)),
    ));
}

/// Display width of one character; control characters take no cell.
fn char_width(character: char) -> usize {
    UnicodeWidthChar::width(character).unwrap_or(0)
}

/// Display column where `column` (a character index) starts.
fn column_offset(chars: &[char], column: usize) -> usize {
    chars
        .iter()
        .take(column)
        .map(|character| char_width(*character))
        .sum()
}

/// Character index to render a line from, so the cursor stays inside `width`
/// columns.
///
/// Offsets are columns, not characters: a CJK line is twice as wide as its
/// character count, so scrolling by characters left the newest input outside
/// the box and the user could not see what they were typing.
fn scroll_start(chars: &[char], column: usize, width: usize) -> usize {
    if width == 0 {
        return column;
    }
    let cursor = column_offset(chars, column);
    if cursor < width {
        return 0;
    }
    // Leave one column for the cursor itself, then move right until it fits.
    let target = cursor + 1 - width;
    let mut used = 0;
    let mut index = 0;
    while index < chars.len() && used < target {
        used += char_width(chars[index]);
        index += 1;
    }
    index.min(column)
}

/// The run of characters from `start` that fits in `width` columns.
fn window_text(chars: &[char], start: usize, width: usize) -> String {
    let mut text = String::new();
    let mut used = 0;
    for character in chars.iter().skip(start) {
        let cell = char_width(*character);
        if used + cell > width {
            break;
        }
        used += cell;
        text.push(*character);
    }
    text
}

fn render_footer(frame: &mut Frame, app: &App, area: Rect) {
    frame.render_widget(Clear, area);
    let mut spans = vec![
        Span::styled(
            app.settings.model.clone(),
            Style::new().fg(app.theme.accent),
        ),
        Span::styled("  |  ", Style::new().fg(app.theme.dim)),
        Span::styled(
            app.cwd.display().to_string(),
            Style::new().fg(app.theme.dim),
        ),
    ];
    if let Some(tps) = app.tokens_per_second {
        spans.push(Span::styled("  |  ", Style::new().fg(app.theme.dim)));
        spans.push(Span::styled(
            format!("{tps:.0} tok/s"),
            Style::new().fg(app.theme.text),
        ));
    }
    if let Some(percent) = app.context_percent() {
        spans.push(Span::styled("  |  ", Style::new().fg(app.theme.dim)));
        spans.push(Span::styled(
            format!(
                "ctx {percent:.0}%/{}  ",
                compact_tokens(app.settings.context_budget())
            ),
            Style::new().fg(if percent >= 80.0 {
                app.theme.error
            } else {
                app.theme.dim
            }),
        ));
    }
    if app.usage.total() > 0 {
        spans.push(Span::styled("  |  ", Style::new().fg(app.theme.dim)));
        let cost = app
            .settings
            .usage_cost(&app.usage)
            .map(|cost| format!("  ${:.4}", cost))
            .unwrap_or_default();
        spans.push(Span::styled(
            format!("in {} / out {}{cost}", app.usage.input, app.usage.output),
            Style::new().fg(app.theme.dim),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_status(frame: &mut Frame, app: &App, area: Rect) {
    frame.render_widget(Clear, area);
    // This line is one row, so anything at the right end is the first thing a
    // narrow terminal truncates; the state that matters most goes first.
    let mut spans = Vec::new();
    // Scrolled away from the bottom, the transcript stops moving and a queued
    // message leaves no visible trace: say so first, or the interface looks
    // broken and the prompt looks dead.
    if !app.follow {
        spans.push(Span::styled(
            "scrolled (Ctrl+End follows) ",
            Style::new().fg(app.theme.accent),
        ));
    }
    if app.settings_open {
        spans.push(Span::styled(
            "settings: Enter save, Esc cancel ",
            Style::new().fg(app.theme.accent),
        ));
    } else if app.running {
        // Whole seconds, read from the same value the loop uses to decide when
        // to repaint: a tenth-of-a-second label would cost ten repaints a
        // second, and each one moves the cursor and resets its blink.
        spans.push(Span::styled(
            format!("running {}s ", app.elapsed_seconds()),
            Style::new().fg(app.theme.accent),
        ));
        spans.push(Span::styled(" Esc abort", Style::new().fg(app.theme.dim)));
        spans.push(Span::styled(
            "  Enter steer  Alt+Enter follow-up",
            Style::new().fg(app.theme.dim),
        ));
    } else {
        spans.push(Span::styled("Enter send", Style::new().fg(app.theme.dim)));
        spans.push(Span::styled("  /help", Style::new().fg(app.theme.dim)));
        spans.push(Span::styled(
            "  Ctrl+C quit",
            Style::new().fg(app.theme.dim),
        ));
        spans.push(Span::styled(
            "  PgUp/PgDn scroll",
            Style::new().fg(app.theme.dim),
        ));
    }
    let (steering, follow_up) = app.queue.counts();
    if steering > 0 || follow_up > 0 {
        spans.push(Span::styled(
            format!("  queued {steering}s/{follow_up}f"),
            Style::new().fg(app.theme.accent),
        ));
    }
    // Paint the state that actually drives the terminal, never a copy of it.
    if app.completion.is_some() {
        spans.push(Span::styled(
            "  Up/Down select  Enter apply",
            Style::new().fg(app.theme.dim),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The `/session resume` session picker.
fn render_resume(
    frame: &mut Frame,
    state: &crate::tui::app::ResumeState,
    theme: &crate::tui::theme::Theme,
) {
    const VISIBLE: usize = 11;
    let sessions = state.filtered();
    let shown = sessions.len().min(VISIBLE) as u16;
    let area = centered_rect(frame.area(), 78, (shown + 5).min(frame.area().height));
    frame.render_widget(Clear, area);
    let block = Block::bordered()
        .title(" resume session ")
        .border_style(Style::new().fg(theme.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line<'static>> = Vec::new();
    let start = state.index.saturating_sub(VISIBLE - 1);
    for (offset, session) in sessions.iter().skip(start).take(VISIBLE).enumerate() {
        let index = start + offset;
        let label = session
            .name
            .clone()
            .unwrap_or_else(|| session.id.chars().take(8).collect());
        let style = if index == state.index {
            Style::new().fg(Color::Black).bg(theme.accent)
        } else {
            Style::new()
        };
        lines.push(Line::styled(
            format!(
                " {label:<32} {:>3} msgs  {}",
                session.messages, session.label
            ),
            style,
        ));
    }
    lines.push(Line::default());
    if let Some(renaming) = &state.renaming {
        lines.push(Line::styled(
            format!(" Rename: {renaming}"),
            Style::new().fg(theme.accent),
        ));
    } else {
        lines.push(Line::styled(
            format!(" filter: {}  (Ctrl+D delete  Ctrl+R rename)", state.filter),
            Style::new().fg(theme.dim),
        ));
    }
    lines.push(Line::styled(
        " Up/Down move  Enter open  Esc cancel",
        Style::new().fg(theme.dim),
    ));
    frame.render_widget(Paragraph::new(lines), inner);
}

/// A centered confirmation for a high-risk tool call.
///
/// `pending` is how many calls are waiting, so a turn that issued several at
/// once says so instead of looking like one call that keeps changing.
/// `raising` asks the second question that a session-wide ceiling needs.
fn render_approval(
    frame: &mut Frame,
    request: &ApprovalRequest,
    pending: usize,
    raising: bool,
    theme: &crate::tui::theme::Theme,
) {
    let area = centered_rect(frame.area(), 76, 10);
    frame.render_widget(Clear, area);
    let waiting = if pending > 1 {
        format!(" approve tool ({} waiting) ", pending)
    } else {
        " approve tool ".to_string()
    };
    let block = Block::bordered()
        .title(waiting)
        .border_style(Style::new().fg(theme.error));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let choices = if raising {
        format!(
            " raise the session risk limit to {} and stop asking?   y / Enter confirm     n / Esc back",
            request.risk
        )
    } else {
        " y / Enter once     o allow tool this session     a raise session limit     n / Esc deny"
            .to_string()
    };
    let lines = vec![
        Line::styled(
            format!(" {}  risk={}", request.tool, request.risk),
            Style::new().fg(theme.text).add_modifier(Modifier::BOLD),
        ),
        Line::styled(request.summary.clone(), Style::new().fg(theme.dim)),
        Line::default(),
        Line::styled(choices, Style::new().fg(theme.accent)),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

/// The session tree: one row per entry, indented by depth.
fn render_tree(
    frame: &mut Frame,
    tree: &crate::tui::app::TreeState,
    theme: &crate::tui::theme::Theme,
) {
    let area = centered_rect(frame.area(), 86, 24);
    frame.render_widget(Clear, area);
    let block = Block::bordered()
        .title(" session tree ")
        .border_style(Style::new().fg(theme.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = tree.filtered();
    let visible = inner.height.saturating_sub(3) as usize;
    let selected = tree.index.min(rows.len().saturating_sub(1));
    let start = selected.saturating_sub(visible.saturating_sub(1));
    let mut lines = Vec::new();
    if rows.is_empty() {
        lines.push(Line::styled(
            " no entry matches the filter",
            Style::new().fg(theme.dim),
        ));
    }
    for (index, row) in rows.iter().enumerate().skip(start).take(visible) {
        let style = if index == selected {
            Style::new().fg(Color::Black).bg(theme.accent)
        } else if row.on_branch {
            Style::new().fg(theme.text)
        } else {
            Style::new().fg(theme.dim)
        };
        let indent = " ".repeat((row.depth * 2).min(30));
        let marker = if row.on_branch { "*" } else { " " };
        lines.push(Line::styled(
            format!(
                "{marker}{indent} {:<10} {:<8} {}",
                row.kind, row.id, row.summary
            ),
            style,
        ));
    }
    lines.push(Line::default());
    lines.push(Line::styled(
        format!(
            " filter: {}  ({} row(s), * = active branch)",
            tree.filter,
            rows.len()
        ),
        Style::new().fg(theme.accent),
    ));
    lines.push(Line::styled(
        " type to filter    Up/Down move    Enter checkout    Esc close",
        Style::new().fg(theme.dim),
    ));
    frame.render_widget(Paragraph::new(lines), inner);
}

/// A searchable model list; the highlighted row is the selection.
fn render_model_picker(frame: &mut Frame, app: &App) {
    let Some(picker) = &app.model_picker else {
        return;
    };
    let area = centered_rect(frame.area(), 84, 22);
    frame.render_widget(Clear, area);
    let title = match picker.mode {
        PickMode::Profiles => " models · configured ",
        PickMode::Presets => " models · presets ",
    };
    let block = Block::bordered()
        .title(title)
        .border_style(Style::new().fg(app.theme.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let visible = inner.height.saturating_sub(3) as usize;
    let mut lines = Vec::new();
    let count;
    match picker.mode {
        PickMode::Profiles => {
            let items = picker.items(&app.settings);
            count = items.len();
            let selected = picker.index.min(count.saturating_sub(1));
            let start = selected.saturating_sub(visible.saturating_sub(1));
            for (index, item) in items.iter().enumerate().skip(start).take(visible) {
                let style = if index == selected {
                    Style::new().fg(Color::Black).bg(app.theme.accent)
                } else if matches!(item, PickItem::Profile(_)) {
                    Style::new().fg(app.theme.text)
                } else {
                    Style::new().fg(app.theme.dim)
                };
                let detail = match item {
                    PickItem::Profile(name) => app
                        .settings
                        .model_profiles
                        .iter()
                        .find(|profile| profile.name.eq_ignore_ascii_case(name))
                        .map(|profile| {
                            let active = app
                                .settings
                                .model_profile
                                .as_deref()
                                .is_some_and(|current| current.eq_ignore_ascii_case(&profile.name));
                            format!(
                                "{}{}",
                                profile.summary(),
                                if active { "  ← active" } else { "" }
                            )
                        })
                        .unwrap_or_default(),
                    PickItem::NewFromPreset => "pick a known model, then paste its key".to_string(),
                    PickItem::NewCustom => {
                        "save the model in the panel under a new name".to_string()
                    }
                };
                lines.push(Line::styled(
                    format!(" {:<22} {}", item.label(), detail),
                    style,
                ));
            }
        }
        PickMode::Presets => {
            let models = picker.models();
            count = models.len();
            let selected = picker.index.min(count.saturating_sub(1));
            let start = selected.saturating_sub(visible.saturating_sub(1));
            if models.is_empty() {
                lines.push(Line::styled(
                    " no model matches the filter",
                    Style::new().fg(app.theme.dim),
                ));
            }
            for (index, model) in models.iter().enumerate().skip(start).take(visible) {
                let style = if index == selected {
                    Style::new().fg(Color::Black).bg(app.theme.accent)
                } else {
                    Style::new().fg(app.theme.text)
                };
                let reasoning = if model.reasoning { "  reasoning" } else { "" };
                lines.push(Line::styled(
                    format!(
                        " {:<34} {:<10} ctx {}{reasoning}",
                        model.id,
                        model.provider,
                        wind_pi_base::profiles::compact_tokens(model.context_window as usize)
                    ),
                    style,
                ));
            }
        }
    }
    lines.push(Line::default());
    lines.push(Line::styled(
        format!(" filter: {}  ({} shown)", picker.filter, count),
        Style::new().fg(app.theme.accent),
    ));
    let escape = if picker.mode == PickMode::Presets && app.settings.model_profiles.is_empty() {
        "Esc close"
    } else {
        "Esc back/close"
    };
    lines.push(Line::styled(
        match picker.mode {
            PickMode::Profiles => {
                format!(" type to filter   Up/Down move   Enter select   Delete remove   {escape}")
            }
            PickMode::Presets => format!(" type to filter   Up/Down move   Enter add   {escape}"),
        },
        Style::new().fg(app.theme.dim),
    ));
    frame.render_widget(Paragraph::new(lines), inner);
}

/// A centered question from the model, with its options and the typed answer.
fn render_question(
    frame: &mut Frame,
    pending: &crate::tui::app::PendingQuestion,
    theme: &crate::tui::theme::Theme,
) {
    let height = 8u16 + pending.request.options.len().min(9) as u16;
    let area = centered_rect(frame.area(), 76, height);
    frame.render_widget(Clear, area);
    let block = Block::bordered()
        .title(" question ")
        .border_style(Style::new().fg(theme.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let mut lines = vec![
        Line::styled(
            format!(" {}", pending.request.question),
            Style::new().fg(theme.text).add_modifier(Modifier::BOLD),
        ),
        Line::default(),
    ];
    for (index, option) in pending.request.options.iter().enumerate() {
        lines.push(Line::styled(
            format!(" {}. {option}", index + 1),
            Style::new().fg(theme.dim),
        ));
    }
    if !pending.request.options.is_empty() {
        lines.push(Line::default());
    }
    lines.push(Line::styled(
        format!(" > {}", pending.input),
        Style::new().fg(theme.accent),
    ));
    lines.push(Line::styled(
        " Enter submit    1-9 pick     Esc dismiss",
        Style::new().fg(theme.dim),
    ));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

/// A centered settings panel drawn over the transcript.
fn render_settings(frame: &mut Frame, app: &App) {
    let group = Group::ALL[app.settings_group.min(Group::ALL.len() - 1)];
    let keys = SettingKey::in_group(group);
    // One row per field, the hint line, and room for a validation error.
    let height = (keys.len() as u16 + 4).min(frame.area().height.max(4));
    let area = centered_rect(frame.area(), 78, height);
    frame.render_widget(Clear, area);
    let block = Block::bordered()
        .title(format!(
            " settings · {} ({}/{}) ",
            group.title(),
            app.settings_group + 1,
            Group::ALL.len()
        ))
        .border_style(Style::new().fg(app.theme.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line<'static>> = Vec::new();
    for key in &keys {
        let index = key.index();
        let selected = index == app.settings_field;
        let style = if selected {
            Style::new().fg(Color::Black).bg(app.theme.accent)
        } else {
            Style::new()
        };
        let raw = app.settings_draft.field(index);
        // Mask the key except while it is being edited.
        let value = if *key == SettingKey::ApiKey && !selected {
            mask_key(raw)
        } else {
            raw.to_string()
        };
        let label = format!(" {:<16} ", format!("{}:", key.label()));
        if value.is_empty() && !selected {
            // Show what the field expects instead of a blank row.
            let hint = if *key == SettingKey::ModelProfile {
                wind_pi_base::settings::profile_hint(&app.settings)
            } else {
                key.kind().hint()
            };
            lines.push(Line::from(vec![
                Span::styled(label, Style::new().fg(app.theme.dim)),
                Span::styled(hint, Style::new().fg(app.theme.dim)),
            ]));
        } else {
            lines.push(Line::styled(format!("{label}{value}"), style));
        }
    }
    lines.push(Line::styled(
        " Tab/Shift-Tab group  Up/Down field  Enter save  Esc cancel",
        Style::new().fg(app.theme.dim),
    ));
    if let Some(error) = &app.settings_error {
        lines.push(Line::styled(
            format!(" {error}"),
            Style::new().fg(app.theme.error),
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

/// Shows enough of a key to recognize it without printing the whole secret.
fn mask_key(key: &str) -> String {
    let characters: Vec<char> = key.chars().collect();
    if characters.len() <= 8 {
        return "********".to_string();
    }
    let head: String = characters[..4].iter().collect();
    let tail: String = characters[characters.len() - 4..].iter().collect();
    format!("{head}...{tail}")
}

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lines_scroll_by_display_column() {
        // 30 ASCII characters in a 10-column box: the cursor sits on the last
        // column, so the window starts one character before it.
        let chars: Vec<char> = "abcdefghijklmnopqrstuvwxyz0123".chars().collect();
        assert_eq!(scroll_start(&chars, 30, 10), 21);
        assert_eq!(window_text(&chars, 21, 10), "vwxyz0123");
        assert_eq!(scroll_start(&chars, 5, 10), 0);
    }

    #[test]
    fn cjk_lines_scroll_at_half_the_character_count() {
        // Each character is two columns wide, so only five fit in ten columns
        // and the window advances past characters, not cells.
        let chars: Vec<char> = "一二三四五六七八九十".chars().collect();
        let start = scroll_start(&chars, 10, 10);
        assert_eq!(start, 6);
        assert_eq!(window_text(&chars, start, 10), "七八九十");
    }

    #[test]
    fn window_never_splits_a_wide_character() {
        let chars: Vec<char> = "一二三".chars().collect();
        assert_eq!(window_text(&chars, 0, 5), "一二");
        assert_eq!(window_text(&chars, 0, 0), "");
        assert_eq!(scroll_start(&chars, 0, 0), 0);
    }

    #[test]
    fn masks_api_keys() {
        assert_eq!(mask_key(""), "********");
        assert_eq!(mask_key("short"), "********");
        assert_eq!(mask_key("sk-1234567890abcd"), "sk-1...abcd");
    }

    #[test]
    fn formats_context_budgets_compactly() {
        assert_eq!(compact_tokens(0), "0");
        assert_eq!(compact_tokens(999), "999");
        assert_eq!(compact_tokens(1_000), "1k");
        assert_eq!(compact_tokens(128_000), "128k");
        assert_eq!(compact_tokens(200_000), "200k");
        assert_eq!(compact_tokens(1_047_576), "1M");
        assert_eq!(compact_tokens(1_200_000), "1.2M");
        assert_eq!(compact_tokens(2_000_000), "2M");
    }
}
