use crossterm::cursor::{MoveToColumn, MoveUp};
use crossterm::event::{self, Event as TermEvent, KeyCode, KeyEvent, KeyModifiers};
use crossterm::execute;
use crossterm::style::{Color, Print, ResetColor, SetForegroundColor};
use crossterm::terminal::{self, Clear, ClearType};
use mu_core::{CoreError, Event, ModelInfo, ReasoningLevel, SessionSummary, now_unix_secs};
use std::io::{self, Write};
use std::process::Command;
use tokio::sync::mpsc;

pub struct StatusInfo {
    pub model_display: String,
    pub reasoning: Option<ReasoningLevel>,
    pub no_tools: bool,
    pub total_tokens: u64,
    pub last_elapsed_ms: Option<u64>,
}

pub enum PromptAction {
    Submit(String),
    Exit,
}

struct RawModeGuard;

impl RawModeGuard {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

pub fn print_welcome_banner(status: &StatusInfo) {
    let mut out = io::stderr().lock();
    let mode = if status.no_tools { "no-tools" } else { "bash" };
    let _ = execute!(
        out,
        SetForegroundColor(Color::Cyan),
        Print("mu"),
        ResetColor,
        SetForegroundColor(Color::DarkGrey),
        Print(format!(
            " {} · {} · {} · /help for commands, Ctrl+D to exit\n",
            env!("CARGO_PKG_VERSION"),
            status.model_display,
            mode
        )),
        ResetColor,
    );
}

pub fn print_user_echo(prompt: &str) {
    let mut out = io::stderr().lock();
    let _ = execute!(
        out,
        SetForegroundColor(Color::DarkGrey),
        Print("────────────────────────────────────────────────────────\n"),
        SetForegroundColor(Color::Green),
        Print("› "),
        ResetColor,
        Print(format!("{prompt}\n\n")),
    );
}

pub fn read_inline_prompt(
    status: &mut StatusInfo,
    history: &[String],
) -> Result<PromptAction, CoreError> {
    let mut guard = Some(RawModeGuard::enter()?);
    let mut buf = String::new();
    let mut cursor: usize = 0; // byte offset in buf (always on char boundary)
    let mut hist_idx: Option<usize> = None;
    let mut saved_draft = String::new();
    let mut prev_rows: u16 = 0;
    let mut ctrl_c_armed = false;

    render_composer(&buf, cursor, status, &mut prev_rows)?;

    loop {
        let ev = event::read().map_err(|e| CoreError::Io(e.to_string()))?;
        let TermEvent::Key(KeyEvent {
            code, modifiers, ..
        }) = ev
        else {
            if matches!(ev, TermEvent::Resize(_, _)) {
                render_composer(&buf, cursor, status, &mut prev_rows)?;
            }
            continue;
        };

        if !(code == KeyCode::Char('c') && modifiers.contains(KeyModifiers::CONTROL)) {
            ctrl_c_armed = false;
        }

        match (code, modifiers) {
            (KeyCode::Char('d'), m) if m.contains(KeyModifiers::CONTROL) => {
                if buf.is_empty() {
                    clear_composer(&mut prev_rows)?;
                    return Ok(PromptAction::Exit);
                }
            }
            (KeyCode::Char('c'), m) if m.contains(KeyModifiers::CONTROL) => {
                if !buf.is_empty() {
                    buf.clear();
                    cursor = 0;
                    hist_idx = None;
                } else if ctrl_c_armed {
                    clear_composer(&mut prev_rows)?;
                    return Ok(PromptAction::Exit);
                } else {
                    ctrl_c_armed = true;
                }
            }
            (KeyCode::BackTab, _) => {
                status.reasoning = ReasoningLevel::next_in_cycle(status.reasoning);
            }
            (KeyCode::Tab, m) if m.contains(KeyModifiers::SHIFT) => {
                status.reasoning = ReasoningLevel::next_in_cycle(status.reasoning);
            }
            (KeyCode::Char('g'), m) if m.contains(KeyModifiers::CONTROL) => {
                clear_composer(&mut prev_rows)?;
                drop(guard.take());
                match edit_in_external_editor(&buf) {
                    Ok(edited) => {
                        buf = edited;
                        cursor = buf.len();
                        hist_idx = None;
                    }
                    Err(e) => {
                        eprintln!("error: {e}");
                    }
                }
                guard = Some(RawModeGuard::enter()?);
            }
            (KeyCode::Enter, m)
                if m.contains(KeyModifiers::ALT) || m.contains(KeyModifiers::SHIFT) =>
            {
                buf.insert(cursor, '\n');
                cursor += 1;
            }
            (KeyCode::Char('j'), m) if m.contains(KeyModifiers::CONTROL) => {
                buf.insert(cursor, '\n');
                cursor += 1;
            }
            (KeyCode::Enter, _) => {
                let trimmed = buf.trim().to_string();
                if trimmed.is_empty() {
                    continue;
                }
                clear_composer(&mut prev_rows)?;
                return Ok(PromptAction::Submit(trimmed));
            }
            (KeyCode::Backspace, _) => {
                if cursor > 0 {
                    let prev = prev_char_boundary(&buf, cursor);
                    buf.drain(prev..cursor);
                    cursor = prev;
                }
            }
            (KeyCode::Delete, _) => {
                if cursor < buf.len() {
                    let next = next_char_boundary(&buf, cursor);
                    buf.drain(cursor..next);
                }
            }
            (KeyCode::Left, _) => {
                if cursor > 0 {
                    cursor = prev_char_boundary(&buf, cursor);
                }
            }
            (KeyCode::Right, _) => {
                if cursor < buf.len() {
                    cursor = next_char_boundary(&buf, cursor);
                }
            }
            (KeyCode::Home, _) => cursor = 0,
            (KeyCode::End, _) => cursor = buf.len(),
            (KeyCode::Char('a'), m) if m.contains(KeyModifiers::CONTROL) => cursor = 0,
            (KeyCode::Char('e'), m) if m.contains(KeyModifiers::CONTROL) => cursor = buf.len(),
            (KeyCode::Char('u'), m) if m.contains(KeyModifiers::CONTROL) => {
                buf.drain(..cursor);
                cursor = 0;
            }
            (KeyCode::Char('w'), m) if m.contains(KeyModifiers::CONTROL) => {
                let start = prev_word_start(&buf, cursor);
                buf.drain(start..cursor);
                cursor = start;
            }
            (KeyCode::Up, _) => {
                if !history.is_empty() && !buf.contains('\n') {
                    let next_idx = match hist_idx {
                        None => {
                            saved_draft = buf.clone();
                            history.len() - 1
                        }
                        Some(0) => 0,
                        Some(i) => i - 1,
                    };
                    hist_idx = Some(next_idx);
                    buf = history[next_idx].clone();
                    cursor = buf.len();
                }
            }
            (KeyCode::Down, _) => {
                if let Some(i) = hist_idx {
                    if i + 1 < history.len() {
                        hist_idx = Some(i + 1);
                        buf = history[i + 1].clone();
                    } else {
                        hist_idx = None;
                        buf = saved_draft.clone();
                    }
                    cursor = buf.len();
                }
            }
            (KeyCode::Char(c), m) if !m.contains(KeyModifiers::CONTROL) => {
                buf.insert(cursor, c);
                cursor += c.len_utf8();
            }
            _ => {}
        }

        render_composer(&buf, cursor, status, &mut prev_rows)?;
    }
}

fn clear_composer(prev_rows: &mut u16) -> io::Result<()> {
    let mut out = io::stderr().lock();
    if *prev_rows > 0 {
        execute!(
            out,
            MoveUp(*prev_rows),
            MoveToColumn(0),
            Clear(ClearType::FromCursorDown)
        )?;
        *prev_rows = 0;
    } else {
        execute!(out, MoveToColumn(0), Clear(ClearType::FromCursorDown))?;
    }
    out.flush()
}

fn render_composer(
    buf: &str,
    cursor: usize,
    status: &StatusInfo,
    prev_rows: &mut u16,
) -> io::Result<()> {
    let (cols, _) = terminal::size().unwrap_or((80, 24));
    let width = cols.max(20) as usize;

    let mut out = io::stderr().lock();
    if *prev_rows > 0 {
        execute!(
            out,
            MoveUp(*prev_rows),
            MoveToColumn(0),
            Clear(ClearType::FromCursorDown)
        )?;
    } else {
        execute!(out, MoveToColumn(0), Clear(ClearType::FromCursorDown))?;
    }

    let rule: String = "─".repeat(width.min(72));
    execute!(
        out,
        SetForegroundColor(Color::DarkGrey),
        Print(format!("{rule}\r\n")),
        ResetColor,
    )?;

    let lines: Vec<&str> = buf.split('\n').collect();
    let mut input_rows: u16 = 0;
    for (idx, line) in lines.iter().enumerate() {
        if idx == 0 {
            execute!(
                out,
                SetForegroundColor(Color::Green),
                Print("› "),
                ResetColor,
                Print(format!("{line}\r\n")),
            )?;
        } else {
            execute!(
                out,
                SetForegroundColor(Color::DarkGrey),
                Print("· "),
                ResetColor,
                Print(format!("{line}\r\n")),
            )?;
        }
        let line_cols = 2 + line.chars().count();
        input_rows += ((line_cols.max(1) - 1) / width) as u16 + 1;
    }

    let reasoning_str = match status.reasoning {
        Some(r) => format!("{r:?}").to_ascii_lowercase(),
        None => "default".to_string(),
    };
    let elapsed_str = match status.last_elapsed_ms {
        Some(ms) => format!(" · {:.1}s", ms as f64 / 1000.0),
        None => String::new(),
    };
    let tok_str = if status.total_tokens > 0 {
        format!(" · {} tok", status.total_tokens)
    } else {
        String::new()
    };
    let footer = format!(
        "  {} · reasoning: {}{}{} · /help",
        status.model_display, reasoning_str, tok_str, elapsed_str
    );
    execute!(
        out,
        SetForegroundColor(Color::DarkGrey),
        Print(footer),
        ResetColor,
    )?;

    // Total lines printed below start: 1 (rule) + input_rows (each ended with \r\n)
    // Cursor is currently on the footer line (which has no trailing \r\n).
    let total_rows_below_start = 1 + input_rows;

    // Position visual cursor on the right line/column inside the input area
    let before_cursor = &buf[..cursor];
    let cur_line_idx = before_cursor.matches('\n').count();
    let cur_col_chars = before_cursor
        .rsplit_once('\n')
        .map(|(_, tail)| tail.chars().count())
        .unwrap_or_else(|| before_cursor.chars().count());

    // Calculate how many screen rows above the footer the cursor belongs
    let mut rows_after_cursor_line: u16 = 0;
    for line in lines.iter().skip(cur_line_idx + 1) {
        let line_cols = 2 + line.chars().count();
        rows_after_cursor_line += ((line_cols.max(1) - 1) / width) as u16 + 1;
    }
    let cur_line_total_cols = 2 + lines[cur_line_idx].chars().count();
    let cur_line_rows = ((cur_line_total_cols.max(1) - 1) / width) as u16 + 1;
    let cur_row_in_line = ((2 + cur_col_chars) / width) as u16;
    let cur_col_in_row = ((2 + cur_col_chars) % width) as u16;

    let rows_up_from_footer =
        1 + rows_after_cursor_line + cur_line_rows.saturating_sub(1 + cur_row_in_line);
    if rows_up_from_footer > 0 {
        execute!(out, MoveUp(rows_up_from_footer), MoveToColumn(cur_col_in_row))?;
    }

    // Track how many rows above the cursor the start of composer is
    *prev_rows = total_rows_below_start.saturating_sub(rows_up_from_footer);
    out.flush()
}

pub async fn render_tui_stream(mut rx: mpsc::UnboundedReceiver<Event>) {
    let mut in_reasoning = false;
    let mut md = MarkdownStreamer::default();
    let mut last_meter: Option<(u64, u64, u32, u64)> = None;

    while let Some(ev) = rx.recv().await {
        match ev {
            Event::ReasoningDelta { text } => {
                let mut err = io::stderr().lock();
                if !in_reasoning {
                    let _ = execute!(
                        err,
                        SetForegroundColor(Color::DarkGrey),
                        Print("thinking › "),
                    );
                    in_reasoning = true;
                }
                let _ = write!(err, "{text}");
                let _ = err.flush();
            }
            Event::TextDelta { text } => {
                if in_reasoning {
                    let mut err = io::stderr().lock();
                    let _ = execute!(err, ResetColor, Print("\n\n"));
                    in_reasoning = false;
                }
                md.push(&text);
            }
            Event::ToolCall {
                name, arguments, ..
            } => {
                if in_reasoning {
                    let mut err = io::stderr().lock();
                    let _ = execute!(err, ResetColor, Print("\n"));
                    in_reasoning = false;
                }
                md.flush_trailing();
                let cmd = arguments
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim_end();
                render_tool_call(&name, cmd);
            }
            Event::ToolResult {
                exit_code,
                duration_ms,
                spilled_path,
                ..
            } => {
                let mut err = io::stderr().lock();
                let (icon, color) = if exit_code == 0 {
                    ("✓", Color::Green)
                } else {
                    ("✗", Color::Red)
                };
                let extra = spilled_path
                    .as_deref()
                    .map(|p| format!(" · spilled: {p}"))
                    .unwrap_or_default();
                let _ = execute!(
                    err,
                    SetForegroundColor(color),
                    Print(format!("  {icon} exit {exit_code}")),
                    SetForegroundColor(Color::DarkGrey),
                    Print(format!(" · {duration_ms}ms{extra}\n")),
                    ResetColor,
                );
            }
            Event::Meter {
                input_tokens,
                output_tokens,
                turn,
                elapsed_ms,
                ..
            } => {
                last_meter = Some((input_tokens, output_tokens, turn, elapsed_ms));
            }
            Event::Done { .. } => {
                if in_reasoning {
                    let mut err = io::stderr().lock();
                    let _ = execute!(err, ResetColor, Print("\n"));
                    in_reasoning = false;
                }
                md.flush_trailing();
                if let Some((input_tokens, output_tokens, turn, elapsed_ms)) = last_meter.take() {
                    let s = elapsed_ms as f64 / 1000.0;
                    let mut err = io::stderr().lock();
                    let _ = execute!(
                        err,
                        SetForegroundColor(Color::DarkGrey),
                        Print(format!(
                            "  [{input_tokens}in/{output_tokens}out · turn {turn} · {s:.1}s]\n"
                        )),
                        ResetColor,
                    );
                }
            }
            Event::Error { message, .. } => {
                md.flush_trailing();
                let mut err = io::stderr().lock();
                let _ = execute!(
                    err,
                    SetForegroundColor(Color::Red),
                    Print(format!("error: {message}\n")),
                    ResetColor,
                );
            }
        }
    }
    md.flush_trailing();
}

const MAX_TOOL_PREVIEW_LINES: usize = 3;

fn render_tool_call(name: &str, cmd: &str) {
    let mut err = io::stderr().lock();
    let lines: Vec<&str> = cmd.lines().collect();
    let first = lines.first().copied().unwrap_or("");
    let _ = execute!(
        err,
        SetForegroundColor(Color::Yellow),
        Print(format!("⚡ {name} ")),
        SetForegroundColor(Color::DarkGrey),
        Print("$ "),
        ResetColor,
        Print(format!("{first}\n")),
    );

    if lines.len() > 1 {
        let body = &lines[1..];
        let shown = body.len().min(MAX_TOOL_PREVIEW_LINES);
        for line in &body[..shown] {
            let _ = execute!(
                err,
                SetForegroundColor(Color::DarkGrey),
                Print(format!("  │ {line}\n")),
                ResetColor,
            );
        }
        if body.len() > MAX_TOOL_PREVIEW_LINES {
            let remaining = body.len() - MAX_TOOL_PREVIEW_LINES;
            let _ = execute!(
                err,
                SetForegroundColor(Color::DarkGrey),
                Print(format!("  └ … (+{remaining} more lines)\n")),
                ResetColor,
            );
        }
    }
}

#[derive(Default)]
struct MarkdownStreamer {
    line_buf: String,
    in_code_block: bool,
}

impl MarkdownStreamer {
    fn push(&mut self, delta: &str) {
        self.line_buf.push_str(delta);
        while let Some(nl) = self.line_buf.find('\n') {
            let line = self.line_buf[..nl].trim_end_matches('\r').to_string();
            self.line_buf.drain(..=nl);
            self.render_line(&line);
        }
    }

    fn flush_trailing(&mut self) {
        if !self.line_buf.is_empty() {
            let line = std::mem::take(&mut self.line_buf);
            self.render_line(line.trim_end_matches('\r'));
        }
    }

    fn render_line(&mut self, line: &str) {
        let mut out = io::stdout().lock();
        let trimmed = line.trim_start();

        if let Some(rest) = trimmed.strip_prefix("```") {
            self.in_code_block = !self.in_code_block;
            let lang = rest.trim();
            if self.in_code_block {
                if lang.is_empty() {
                    let _ = writeln!(out, "\x1b[90m┌──\x1b[0m");
                } else {
                    let _ = writeln!(out, "\x1b[90m┌── {lang}\x1b[0m");
                }
            } else {
                let _ = writeln!(out, "\x1b[90m└──\x1b[0m");
            }
            let _ = out.flush();
            return;
        }

        if self.in_code_block {
            let _ = writeln!(out, "\x1b[90m│ \x1b[36m{line}\x1b[0m");
            let _ = out.flush();
            return;
        }

        if let Some(heading) = strip_heading(trimmed) {
            let _ = writeln!(out, "\x1b[1;36m{heading}\x1b[0m");
            let _ = out.flush();
            return;
        }

        let styled = style_inline_markdown(line);
        let _ = writeln!(out, "{styled}");
        let _ = out.flush();
    }
}

fn strip_heading(trimmed: &str) -> Option<&str> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        trimmed[hashes..].strip_prefix(' ')
    } else {
        None
    }
}

fn style_inline_markdown(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 16);
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut in_bold = false;
    let mut in_code = false;

    while i < len {
        if !in_code && chars[i] == '`' {
            in_code = true;
            out.push_str("\x1b[36m");
            i += 1;
            continue;
        }
        if in_code && chars[i] == '`' {
            in_code = false;
            out.push_str("\x1b[0m");
            if in_bold {
                out.push_str("\x1b[1m");
            }
            i += 1;
            continue;
        }
        if !in_code && i + 1 < len && chars[i] == '*' && chars[i + 1] == '*' {
            in_bold = !in_bold;
            if in_bold {
                out.push_str("\x1b[1m");
            } else {
                out.push_str("\x1b[0m");
            }
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }

    if in_bold || in_code {
        out.push_str("\x1b[0m");
    }
    out
}

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.saturating_sub(1);
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = (idx + 1).min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn prev_word_start(s: &str, cursor: usize) -> usize {
    let bytes = &s[..cursor];
    let trimmed = bytes.trim_end();
    if trimmed.is_empty() {
        return 0;
    }
    trimmed
        .rfind(char::is_whitespace)
        .map(|i| next_char_boundary(trimmed, i))
        .unwrap_or(0)
}

const MAX_PICKER_VISIBLE: usize = 10;

pub fn pick_model_interactive(title: &str, models: &[ModelInfo]) -> Result<String, CoreError> {
    if models.is_empty() {
        return Err(CoreError::Auth(
            "no models available (run `mu auth login codex`, `mu auth login copilot`, or `mu auth login openrouter`)"
                .to_string(),
        ));
    }
    let items: Vec<(String, String)> = models
        .iter()
        .map(|m| (m.id.clone(), m.id.clone()))
        .collect();
    pick_item_interactive(title, "(no matching models)", &items)
}

pub fn pick_session_interactive(
    title: &str,
    sessions: &[SessionSummary],
) -> Result<String, CoreError> {
    if sessions.is_empty() {
        return Err(CoreError::Usage(
            "no saved sessions found for this directory".to_string(),
        ));
    }
    let now = now_unix_secs();
    let items: Vec<(String, String)> = sessions
        .iter()
        .map(|s| {
            let age = format_relative_age(now.saturating_sub(s.updated_at));
            let label = format!("{age:>7} · {:>2} msg · {}", s.message_count, s.preview);
            (s.path.to_string_lossy().to_string(), label)
        })
        .collect();
    pick_item_interactive(title, "(no matching sessions)", &items)
}

fn pick_item_interactive(
    title: &str,
    empty_msg: &str,
    items: &[(String, String)],
) -> Result<String, CoreError> {
    let _guard = RawModeGuard::enter()?;
    let mut filter = String::new();
    let mut selected: usize = 0;
    let mut prev_rows: u16 = 0;

    loop {
        let needle = filter.to_ascii_lowercase();
        let filtered: Vec<&(String, String)> = items
            .iter()
            .filter(|(val, label)| {
                needle.is_empty()
                    || label.to_ascii_lowercase().contains(&needle)
                    || val.to_ascii_lowercase().contains(&needle)
            })
            .collect();

        if filtered.is_empty() {
            selected = 0;
        } else if selected >= filtered.len() {
            selected = filtered.len() - 1;
        }

        render_picker(title, empty_msg, &filter, &filtered, selected, &mut prev_rows)?;

        let ev = event::read().map_err(|e| CoreError::Io(e.to_string()))?;
        let TermEvent::Key(KeyEvent {
            code, modifiers, ..
        }) = ev
        else {
            continue;
        };

        match (code, modifiers) {
            (KeyCode::Esc, _) => {
                clear_composer(&mut prev_rows)?;
                return Err(CoreError::Interrupted);
            }
            (KeyCode::Char('c'), m) if m.contains(KeyModifiers::CONTROL) => {
                clear_composer(&mut prev_rows)?;
                return Err(CoreError::Interrupted);
            }
            (KeyCode::Enter, _) => {
                if let Some((val, _)) = filtered.get(selected) {
                    let chosen = val.clone();
                    clear_composer(&mut prev_rows)?;
                    return Ok(chosen);
                }
            }
            (KeyCode::Up, _) => {
                if !filtered.is_empty() {
                    selected = selected.saturating_sub(1);
                }
            }
            (KeyCode::Down, _) => {
                if !filtered.is_empty() && selected + 1 < filtered.len() {
                    selected += 1;
                }
            }
            (KeyCode::Backspace, _) => {
                filter.pop();
                selected = 0;
            }
            (KeyCode::Char(c), m) if !m.contains(KeyModifiers::CONTROL) => {
                filter.push(c);
                selected = 0;
            }
            _ => {}
        }
    }
}

fn render_picker(
    title: &str,
    empty_msg: &str,
    filter: &str,
    filtered: &[&(String, String)],
    selected: usize,
    prev_rows: &mut u16,
) -> io::Result<()> {
    let mut out = io::stderr().lock();
    if *prev_rows > 0 {
        execute!(
            out,
            MoveUp(*prev_rows),
            MoveToColumn(0),
            Clear(ClearType::FromCursorDown)
        )?;
    } else {
        execute!(out, MoveToColumn(0), Clear(ClearType::FromCursorDown))?;
    }

    let mut rows: u16 = 0;
    execute!(
        out,
        SetForegroundColor(Color::Cyan),
        Print(format!("{title}")),
        SetForegroundColor(Color::DarkGrey),
        Print(" (↑/↓ select, type to filter, Enter confirm, Esc cancel)\r\n"),
        ResetColor,
    )?;
    rows += 1;

    execute!(
        out,
        SetForegroundColor(Color::DarkGrey),
        Print("filter › "),
        ResetColor,
        Print(format!("{filter}\r\n")),
    )?;
    rows += 1;

    if filtered.is_empty() {
        execute!(
            out,
            SetForegroundColor(Color::DarkGrey),
            Print(format!("  {empty_msg}")),
            ResetColor,
        )?;
    } else {
        let start = selected
            .saturating_sub(MAX_PICKER_VISIBLE / 2)
            .min(filtered.len().saturating_sub(MAX_PICKER_VISIBLE));
        let end = (start + MAX_PICKER_VISIBLE).min(filtered.len());

        for (offset, (_, label)) in filtered[start..end].iter().enumerate() {
            let idx = start + offset;
            let is_last = idx + 1 == end && end == filtered.len();
            let suffix = if is_last { "" } else { "\r\n" };
            if idx == selected {
                execute!(
                    out,
                    SetForegroundColor(Color::Green),
                    Print(format!("› {label}{suffix}")),
                    ResetColor,
                )?;
            } else {
                execute!(out, Print(format!("  {label}{suffix}")))?;
            }
            if !is_last {
                rows += 1;
            }
        }
        if end < filtered.len() {
            let more = filtered.len() - end;
            execute!(
                out,
                SetForegroundColor(Color::DarkGrey),
                Print(format!("  … (+{more} more; type to filter)")),
                ResetColor,
            )?;
        }
    }

    *prev_rows = rows;
    out.flush()
}

fn format_relative_age(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

fn edit_in_external_editor(initial: &str) -> Result<String, CoreError> {
    let editor = std::env::var("VISUAL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("EDITOR").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "vi".to_string());

    let path = std::env::temp_dir().join(format!(
        "mu-edit-{}-{}.md",
        std::process::id(),
        now_unix_secs()
    ));
    std::fs::write(&path, initial)?;

    let mut parts = editor.split_whitespace();
    let bin = parts
        .next()
        .ok_or_else(|| CoreError::Usage("empty $EDITOR".to_string()))?;
    let mut cmd = Command::new(bin);
    for arg in parts {
        cmd.arg(arg);
    }
    cmd.arg(&path);

    let status = cmd
        .status()
        .map_err(|e| CoreError::Io(format!("failed to launch editor '{editor}': {e}")))?;

    let content = std::fs::read_to_string(&path).unwrap_or_else(|_| initial.to_string());
    let _ = std::fs::remove_file(&path);

    if !status.success() {
        return Err(CoreError::Io(format!(
            "editor '{editor}' exited with status {status}"
        )));
    }

    Ok(content.trim_end_matches(['\r', '\n']).to_string())
}
