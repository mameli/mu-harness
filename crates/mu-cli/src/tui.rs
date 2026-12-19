use crossterm::cursor::{MoveToColumn, MoveUp};
use crossterm::event::{self, Event as TermEvent, KeyCode, KeyEvent, KeyModifiers};
use crossterm::execute;
use crossterm::style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor};
use crossterm::terminal::{self, Clear, ClearType};
use mu_core::{CoreError, Event, ModelInfo, ReasoningLevel, SessionSummary, TuiConfig, now_unix_secs};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tokio::sync::mpsc;

pub struct StatusInfo {
    pub model_display: String,
    pub reasoning: Option<ReasoningLevel>,
    pub no_tools: bool,
    pub no_config: bool,
    pub sandbox_label: Option<String>,
    pub cwd: PathBuf,
    pub tui: TuiConfig,
    pub input_tokens: u64,
    pub output_tokens: u64,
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

fn accent_color(name: &str) -> Option<Color> {
    match name.trim().to_ascii_lowercase().as_str() {
        "green" => Some(Color::Green),
        "cyan" => Some(Color::Cyan),
        "blue" => Some(Color::Blue),
        "magenta" => Some(Color::Magenta),
        "yellow" => Some(Color::Yellow),
        "red" => Some(Color::Red),
        "white" => Some(Color::White),
        "none" | "default" | "" => None,
        _ => Some(Color::Green),
    }
}

pub fn print_welcome_banner(status: &StatusInfo) {
    let mut out = io::stderr().lock();
    let mode = if status.no_tools {
        "no-tools".to_string()
    } else if let Some(ref sb) = status.sandbox_label {
        format!("bash ({sb})")
    } else {
        "bash".to_string()
    };
    let dir = format_short_cwd(&status.cwd);
    let branch_suffix = if status.tui.show_git_branch {
        detect_git_branch(&status.cwd)
            .map(|b| format!(" ({b})"))
            .unwrap_or_default()
    } else {
        String::new()
    };

    let _ = execute!(out, SetAttribute(Attribute::Bold));
    if let Some(c) = accent_color(&status.tui.accent) {
        let _ = execute!(out, SetForegroundColor(c));
    }
    let _ = execute!(
        out,
        Print("μ "),
        ResetColor,
        SetAttribute(Attribute::Bold),
        Print("mu"),
        SetAttribute(Attribute::Reset),
        SetAttribute(Attribute::Dim),
        Print(format!(
            " {}  {dir}{branch_suffix} · {mode}\n",
            env!("CARGO_PKG_VERSION"),
        )),
        SetAttribute(Attribute::Reset),
    );
}

pub fn print_user_echo(prompt: &str, tui: &TuiConfig) {
    let mut out = io::stderr().lock();
    let accent = accent_color(&tui.accent);
    let _ = execute!(out, Print("\n"));
    for line in prompt.lines() {
        if let Some(c) = accent {
            let _ = execute!(out, SetForegroundColor(c));
        }
        let _ = execute!(
            out,
            Print("┃ "),
            ResetColor,
            SetAttribute(Attribute::Bold),
            Print(format!("{line}\n")),
            SetAttribute(Attribute::Reset),
        );
    }
    let _ = execute!(out, Print("\n"));
}

pub fn print_shell_escape(
    cmd: &str,
    output: &str,
    exit_code: i32,
    duration_ms: u64,
    add_to_context: bool,
) {
    let mut out = io::stderr().lock();
    let _ = execute!(
        out,
        Print("\n"),
        SetForegroundColor(Color::Yellow),
        SetAttribute(Attribute::Bold),
        Print("$ "),
        ResetColor,
        SetAttribute(Attribute::Bold),
        Print(format!("{cmd}\n")),
        SetAttribute(Attribute::Reset),
    );

    let cleaned = output
        .strip_prefix("[stderr]\n")
        .unwrap_or(output)
        .trim_end();
    if !cleaned.is_empty() {
        for line in cleaned.lines() {
            if line == "[stderr]" {
                continue;
            }
            let _ = execute!(out, Print(format!("  {line}\n")));
        }
    }

    let (icon, color, status_label) = if exit_code == 0 {
        ("✓", Color::Green, "✓".to_string())
    } else {
        ("✗", Color::Red, format!("✗ exit {exit_code}"))
    };
    let _ = icon;
    let ctx_label = if add_to_context { "in context" } else { "local" };
    let _ = execute!(
        out,
        SetForegroundColor(color),
        Print(format!("  {status_label}")),
        ResetColor,
        SetAttribute(Attribute::Dim),
        Print(format!(" · {duration_ms}ms · {ctx_label}\n\n")),
        SetAttribute(Attribute::Reset),
    );
}

fn format_short_cwd(cwd: &Path) -> String {
    if let Ok(home) = std::env::var("HOME")
        && let Ok(rel) = cwd.strip_prefix(&home)
    {
        if rel.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", rel.display());
    }
    cwd.display().to_string()
}

fn detect_git_branch(cwd: &Path) -> Option<String> {
    let mut dir = Some(cwd);
    while let Some(cur) = dir {
        let head = cur.join(".git").join("HEAD");
        if let Ok(raw) = std::fs::read_to_string(&head) {
            let trimmed = raw.trim();
            if let Some(ref_path) = trimmed.strip_prefix("ref: ") {
                let branch = ref_path
                    .strip_prefix("refs/heads/")
                    .unwrap_or(ref_path);
                return Some(branch.to_string());
            }
            if trimmed.len() >= 7 {
                return Some(trimmed[..7].to_string());
            }
            return None;
        }
        dir = cur.parent();
    }
    None
}

const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/model", "switch model or open picker"),
    ("/default", "save active model as default"),
    ("/reasoning", "set reasoning (off|low|medium|high|default)"),
    ("/skill", "load a skill from ~/.agents/skills"),
    ("/resume", "pick a saved session to resume"),
    ("/compact", "summarize conversation into compact context"),
    ("/copy", "copy last assistant response to clipboard"),
    ("/clear", "clear context and start a fresh session"),
    ("/help", "show commands and shortcuts"),
    ("/exit", "exit mu"),
];

const MAX_COMPLETIONS: usize = 6;
const MAX_CACHED_FILES: usize = 1500;
const MAX_FILE_DEPTH: usize = 5;

struct CompletionMenu {
    token_start: usize,
    is_file: bool,
    items: Vec<(String, String)>, // (insert_value, description)
    selected: usize,
}

pub fn discover_skills(cwd: &Path) -> Vec<(String, PathBuf)> {
    let mut found: std::collections::BTreeMap<String, PathBuf> = std::collections::BTreeMap::new();
    let mut dirs: Vec<PathBuf> = vec![cwd.join("skills")];
    if let Ok(home) = std::env::var("HOME") {
        let home_path = PathBuf::from(home);
        dirs.push(home_path.join(".agents").join("skills"));
        dirs.push(home_path.join(".claude").join("skills"));
    }
    for dir in dirs {
        let Ok(canon_dir) = std::fs::canonicalize(&dir) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || found.contains_key(&name) {
                continue;
            }
            let skill_md = entry.path().join("SKILL.md");
            if skill_md.is_file()
                && let Ok(canon_skill) = std::fs::canonicalize(&skill_md)
                && canon_skill.starts_with(&canon_dir)
            {
                found.insert(name, canon_skill);
            }
        }
    }
    found.into_iter().collect()
}

pub fn pick_skill_interactive(
    title: &str,
    skills: &[(String, PathBuf)],
) -> Result<String, CoreError> {
    if skills.is_empty() {
        return Err(CoreError::Usage(
            "no skills found in ./skills or ~/.agents/skills".to_string(),
        ));
    }
    let items: Vec<(String, String)> = skills
        .iter()
        .map(|(name, _)| (name.clone(), name.clone()))
        .collect();
    pick_item_interactive(title, "(no matching skills)", &items)
}

fn compute_completions(
    buf: &str,
    cursor: usize,
    cwd: &Path,
    allow_files: bool,
    allow_skills: bool,
    cached_files: &mut Option<Vec<String>>,
    cached_skills: &mut Option<Vec<String>>,
    prev_selected: usize,
) -> Option<CompletionMenu> {
    let before = &buf[..cursor];

    // 1a. /skill <name> completion
    if allow_skills
        && let Some(rest) = before.strip_prefix("/skill ")
        && !rest.contains(char::is_whitespace)
    {
        let skills = cached_skills.get_or_insert_with(|| {
            discover_skills(cwd)
                .into_iter()
                .map(|(name, _)| name)
                .collect()
        });
        let needle = rest.to_ascii_lowercase();
        let mut matches: Vec<&String> = skills
            .iter()
            .filter(|name| needle.is_empty() || name.to_ascii_lowercase().contains(&needle))
            .collect();
        if matches.is_empty() {
            return None;
        }
        matches.sort_by_key(|name| {
            let lower = name.to_ascii_lowercase();
            let prefix_rank = if needle.is_empty() || lower.starts_with(&needle) {
                0
            } else {
                1
            };
            (prefix_rank, name.len(), lower)
        });
        let items: Vec<(String, String)> = matches
            .into_iter()
            .take(MAX_COMPLETIONS)
            .map(|name| (name.clone(), String::new()))
            .collect();
        let selected = prev_selected.min(items.len() - 1);
        return Some(CompletionMenu {
            token_start: "/skill ".len(),
            is_file: false,
            items,
            selected,
        });
    }

    // 1b. Slash commands + /<skill-name>: only at start of input, before any whitespace
    if before.starts_with('/') && !before.contains(char::is_whitespace) {
        let needle = before.to_ascii_lowercase();
        let skill_needle = needle.strip_prefix('/').unwrap_or("");
        let mut items: Vec<(String, String)> = SLASH_COMMANDS
            .iter()
            .filter(|(cmd, _)| cmd.starts_with(&needle))
            .map(|(cmd, desc)| ((*cmd).to_string(), (*desc).to_string()))
            .collect();

        if allow_skills && items.len() < MAX_COMPLETIONS {
            let skills = cached_skills.get_or_insert_with(|| {
                discover_skills(cwd)
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect()
            });
            let mut matched_skills: Vec<&String> = skills
                .iter()
                .filter(|name| {
                    let lower = name.to_ascii_lowercase();
                    (skill_needle.is_empty() || lower.contains(skill_needle))
                        && !SLASH_COMMANDS
                            .iter()
                            .any(|(cmd, _)| cmd.strip_prefix('/') == Some(name.as_str()))
                })
                .collect();
            matched_skills.sort_by_key(|name| {
                let lower = name.to_ascii_lowercase();
                let prefix_rank = if skill_needle.is_empty() || lower.starts_with(skill_needle) {
                    0
                } else {
                    1
                };
                (prefix_rank, name.len(), lower)
            });
            for name in matched_skills
                .into_iter()
                .take(MAX_COMPLETIONS - items.len())
            {
                items.push((format!("/{name}"), "skill".to_string()));
            }
        }

        items.truncate(MAX_COMPLETIONS);
        if items.is_empty() {
            return None;
        }
        let selected = prev_selected.min(items.len() - 1);
        return Some(CompletionMenu {
            token_start: 0,
            is_file: false,
            items,
            selected,
        });
    }

    // 2. @file completion: token immediately before cursor starts with '@' (disabled under --no-tools)
    if !allow_files {
        return None;
    }
    let token_start = before
        .rfind(char::is_whitespace)
        .map(|i| next_char_boundary(before, i))
        .unwrap_or(0);
    let token = &before[token_start..];
    let query = token.strip_prefix('@')?;

    let files = cached_files.get_or_insert_with(|| collect_cwd_files(cwd));
    let needle = query.to_ascii_lowercase();

    let mut matches: Vec<&String> = files
        .iter()
        .filter(|path| needle.is_empty() || path.to_ascii_lowercase().contains(&needle))
        .collect();
    if matches.is_empty() {
        return None;
    }

    // Prefer prefix matches and shorter paths
    matches.sort_by_key(|p| {
        let lower = p.to_ascii_lowercase();
        let prefix_rank = if needle.is_empty() || lower.starts_with(&needle) {
            0
        } else {
            1
        };
        (prefix_rank, p.len(), lower)
    });

    let items: Vec<(String, String)> = matches
        .into_iter()
        .take(MAX_COMPLETIONS)
        .map(|p| (format!("@{p}"), String::new()))
        .collect();
    let selected = prev_selected.min(items.len() - 1);
    Some(CompletionMenu {
        token_start,
        is_file: true,
        items,
        selected,
    })
}

fn collect_cwd_files(cwd: &Path) -> Vec<String> {
    let mut out = Vec::new();
    collect_files_rec(cwd, cwd, 0, &mut out);
    out.sort();
    out
}

fn collect_files_rec(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > MAX_FILE_DEPTH || out.len() >= MAX_CACHED_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_CACHED_FILES {
            break;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            ".git" | "target" | "node_modules" | ".venv" | "__pycache__" | ".next" | "dist" | "vendor"
        ) {
            continue;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            collect_files_rec(root, &path, depth + 1, out);
        } else if ft.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_string_lossy().to_string());
        }
    }
}

fn apply_completion(buf: &mut String, cursor: &mut usize, menu: &CompletionMenu) {
    let Some((val, desc)) = menu.items.get(menu.selected) else {
        return;
    };
    let mut replacement = val.clone();
    // Add trailing space for @file, /skill <name>, /<skill-name>, or commands that accept arguments
    let add_space = menu.is_file
        || menu.token_start > 0
        || desc == "skill"
        || matches!(
            val.as_str(),
            "/model" | "/reasoning" | "/compact" | "/skill"
        );
    if add_space {
        replacement.push(' ');
    }
    buf.replace_range(menu.token_start..*cursor, &replacement);
    *cursor = menu.token_start + replacement.len();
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
    let mut cached_files: Option<Vec<String>> = None;
    let mut cached_skills: Option<Vec<String>> = None;
    let mut menu_selected: usize = 0;
    let mut menu_dismissed = false;

    render_composer(&buf, cursor, status, None, &mut prev_rows)?;

    loop {
        let menu = if menu_dismissed || !status.tui.completions {
            None
        } else {
            compute_completions(
                &buf,
                cursor,
                &status.cwd,
                !status.no_tools,
                !status.no_config,
                &mut cached_files,
                &mut cached_skills,
                menu_selected,
            )
        };
        if let Some(ref m) = menu {
            menu_selected = m.selected;
        }

        let ev = event::read().map_err(|e| CoreError::Io(e.to_string()))?;
        let TermEvent::Key(KeyEvent {
            code, modifiers, ..
        }) = ev
        else {
            if matches!(ev, TermEvent::Resize(_, _)) {
                render_composer(&buf, cursor, status, menu.as_ref(), &mut prev_rows)?;
            }
            continue;
        };

        if !(code == KeyCode::Char('c') && modifiers.contains(KeyModifiers::CONTROL)) {
            ctrl_c_armed = false;
        }

        match (code, modifiers) {
            (KeyCode::Esc, _) => {
                if menu.is_some() {
                    menu_dismissed = true;
                }
            }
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
                    menu_dismissed = false;
                    menu_selected = 0;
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
            (KeyCode::Tab, _) => {
                if let Some(ref m) = menu {
                    apply_completion(&mut buf, &mut cursor, m);
                    menu_selected = 0;
                    menu_dismissed = false;
                }
            }
            (KeyCode::Char('g'), m) if m.contains(KeyModifiers::CONTROL) => {
                clear_composer(&mut prev_rows)?;
                drop(guard.take());
                match edit_in_external_editor(&buf) {
                    Ok(edited) => {
                        buf = edited;
                        cursor = buf.len();
                        hist_idx = None;
                        menu_dismissed = false;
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
                menu_dismissed = false;
            }
            (KeyCode::Char('j'), m) if m.contains(KeyModifiers::CONTROL) => {
                buf.insert(cursor, '\n');
                cursor += 1;
                menu_dismissed = false;
            }
            (KeyCode::Enter, _) => {
                if let Some(ref m) = menu {
                    let chosen = &m.items[m.selected].0;
                    let current_token = buf[m.token_start..cursor].trim();
                    let is_exact = !m.is_file && current_token == chosen;
                    if !is_exact {
                        apply_completion(&mut buf, &mut cursor, m);
                        menu_selected = 0;
                        menu_dismissed = false;
                        let next_menu = compute_completions(
                            &buf,
                            cursor,
                            &status.cwd,
                            !status.no_tools,
                            !status.no_config,
                            &mut cached_files,
                            &mut cached_skills,
                            0,
                        );
                        render_composer(&buf, cursor, status, next_menu.as_ref(), &mut prev_rows)?;
                        continue;
                    }
                }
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
                    menu_dismissed = false;
                    menu_selected = 0;
                }
            }
            (KeyCode::Delete, _) => {
                if cursor < buf.len() {
                    let next = next_char_boundary(&buf, cursor);
                    buf.drain(cursor..next);
                    menu_dismissed = false;
                    menu_selected = 0;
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
                menu_dismissed = false;
                menu_selected = 0;
            }
            (KeyCode::Char('w'), m) if m.contains(KeyModifiers::CONTROL) => {
                let start = prev_word_start(&buf, cursor);
                buf.drain(start..cursor);
                cursor = start;
                menu_dismissed = false;
                menu_selected = 0;
            }
            (KeyCode::Up, _) => {
                if let Some(ref m) = menu {
                    menu_selected = m.selected.saturating_sub(1);
                } else if !history.is_empty() && !buf.contains('\n') {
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
                    menu_dismissed = true;
                }
            }
            (KeyCode::Down, _) => {
                if let Some(ref m) = menu {
                    if m.selected + 1 < m.items.len() {
                        menu_selected = m.selected + 1;
                    }
                } else if let Some(i) = hist_idx {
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
                menu_dismissed = false;
                menu_selected = 0;
            }
            _ => {}
        }

        let next_menu = if menu_dismissed || !status.tui.completions {
            None
        } else {
            compute_completions(
                &buf,
                cursor,
                &status.cwd,
                !status.no_tools,
                !status.no_config,
                &mut cached_files,
                &mut cached_skills,
                menu_selected,
            )
        };
        render_composer(&buf, cursor, status, next_menu.as_ref(), &mut prev_rows)?;
    }
}

fn rewind_and_clear(out: &mut impl Write, prev_rows: u16) -> io::Result<()> {
    if prev_rows > 0 {
        execute!(
            out,
            MoveUp(prev_rows),
            MoveToColumn(0),
            Clear(ClearType::FromCursorDown)
        )
    } else {
        execute!(out, MoveToColumn(0), Clear(ClearType::FromCursorDown))
    }
}

fn clear_composer(prev_rows: &mut u16) -> io::Result<()> {
    let mut out = io::stderr().lock();
    rewind_and_clear(&mut out, *prev_rows)?;
    *prev_rows = 0;
    out.flush()
}

fn render_composer(
    buf: &str,
    cursor: usize,
    status: &StatusInfo,
    menu: Option<&CompletionMenu>,
    prev_rows: &mut u16,
) -> io::Result<()> {
    let (cols, _) = terminal::size().unwrap_or((80, 24));
    let width = cols.max(20) as usize;
    let accent = accent_color(&status.tui.accent);
    let sym = if status.tui.prompt_symbol.trim().is_empty() {
        "›"
    } else {
        status.tui.prompt_symbol.trim()
    };
    let prefix_chars = sym.chars().count() + 1; // "<sym> "

    let mut out = io::stderr().lock();
    rewind_and_clear(&mut out, *prev_rows)?;

    let rule: String = "─".repeat(width.min(80));
    let top_border_rows: u16 = if status.tui.borders {
        execute!(
            out,
            SetAttribute(Attribute::Dim),
            Print(format!("{rule}\r\n")),
            SetAttribute(Attribute::Reset),
        )?;
        1
    } else {
        0
    };

    let lines: Vec<&str> = buf.split('\n').collect();
    let mut input_rows: u16 = 0;

    let mut dim_parts: Vec<String> = Vec::new();
    if let Some(ref sb) = status.sandbox_label
        && !status.no_tools
    {
        dim_parts.push(format!("sandbox: {sb}"));
    }
    if status.tui.show_reasoning {
        let reasoning_str = match status.reasoning {
            Some(r) => format!("{r:?}").to_ascii_lowercase(),
            None => "default".to_string(),
        };
        dim_parts.push(format!("reasoning: {reasoning_str}"));
    }
    if status.tui.show_tokens && status.input_tokens + status.output_tokens > 0 {
        dim_parts.push(format!("{}↑ {}↓", status.input_tokens, status.output_tokens));
    }
    if status.tui.show_elapsed
        && let Some(ms) = status.last_elapsed_ms
    {
        dim_parts.push(format!("{:.1}s", ms as f64 / 1000.0));
    }
    if status.tui.show_hints {
        dim_parts.push("Shift+Tab · Ctrl+G".to_string());
    }

    let show_model = status.tui.show_model;
    let has_footer = status.tui.footer && (show_model || !dim_parts.is_empty());
    let has_bottom_border = status.tui.borders;
    let has_menu = menu.is_some();
    let trailing_after_input = has_bottom_border || has_footer || has_menu;

    if buf.is_empty() {
        let max_ph = width.saturating_sub(prefix_chars + 1);
        let ph: String = status.tui.placeholder.chars().take(max_ph).collect();
        execute!(out, SetAttribute(Attribute::Bold))?;
        if let Some(c) = accent {
            execute!(out, SetForegroundColor(c))?;
        }
        execute!(
            out,
            Print(format!("{sym} ")),
            ResetColor,
            SetAttribute(Attribute::Reset),
            SetAttribute(Attribute::Dim),
            Print(ph),
            SetAttribute(Attribute::Reset),
        )?;
        if trailing_after_input {
            execute!(out, Print("\r\n"))?;
        }
        input_rows = 1;
    } else {
        let cont_prefix = format!("{:>w$}", "· ", w = prefix_chars);
        for (idx, line) in lines.iter().enumerate() {
            let is_last_line = idx + 1 == lines.len();
            if idx == 0 {
                execute!(out, SetAttribute(Attribute::Bold))?;
                if let Some(c) = accent {
                    execute!(out, SetForegroundColor(c))?;
                }
                execute!(
                    out,
                    Print(format!("{sym} ")),
                    ResetColor,
                    SetAttribute(Attribute::Reset),
                    Print(line),
                )?;
            } else {
                execute!(
                    out,
                    SetAttribute(Attribute::Dim),
                    Print(&cont_prefix),
                    SetAttribute(Attribute::Reset),
                    Print(line),
                )?;
            }
            if !is_last_line || trailing_after_input {
                execute!(out, Print("\r\n"))?;
            }
            let line_cols = prefix_chars + line.chars().count();
            input_rows += ((line_cols.max(1) - 1) / width) as u16 + 1;
        }
    }

    let mut below_input_rows: u16 = 0;

    if has_bottom_border {
        execute!(
            out,
            SetAttribute(Attribute::Dim),
            Print(if has_footer {
                format!("{rule}\r\n")
            } else {
                rule.clone()
            }),
            SetAttribute(Attribute::Reset),
        )?;
        below_input_rows += 1;
    }

    if has_footer {
        execute!(out, Print("  "))?;
        if show_model {
            execute!(
                out,
                SetAttribute(Attribute::Bold),
                Print(&status.model_display),
                SetAttribute(Attribute::Reset),
            )?;
        }
        if !dim_parts.is_empty() {
            let sep = if show_model { " · " } else { "" };
            execute!(
                out,
                SetAttribute(Attribute::Dim),
                Print(format!("{sep}{}", dim_parts.join(" · "))),
                SetAttribute(Attribute::Reset),
            )?;
        }
        below_input_rows += 1;
    }

    if let Some(m) = menu {
        for (idx, (val, desc)) in m.items.iter().enumerate() {
            let max_line = width.saturating_sub(4);
            let label = if desc.is_empty() {
                val.chars().take(max_line).collect::<String>()
            } else {
                format!("{val:<12} {desc}")
                    .chars()
                    .take(max_line)
                    .collect::<String>()
            };
            let leading = if idx == 0 && !has_bottom_border && !has_footer {
                "  "
            } else {
                "\r\n  "
            };
            if idx == m.selected {
                execute!(out, Print(leading), SetAttribute(Attribute::Bold))?;
                if let Some(c) = accent {
                    execute!(out, SetForegroundColor(c))?;
                }
                execute!(
                    out,
                    Print(format!("› {label}")),
                    ResetColor,
                    SetAttribute(Attribute::Reset),
                )?;
            } else {
                execute!(
                    out,
                    Print(leading),
                    SetAttribute(Attribute::Dim),
                    Print(format!("  {label}")),
                    SetAttribute(Attribute::Reset),
                )?;
            }
            below_input_rows += 1;
        }
    }

    // Cursor sits on the last printed row (which never ends with \r\n).
    // Rows below start = top_border_rows + (input_rows - 1 if !trailing_after_input else input_rows + below_input_rows - 1).
    let total_rows_below_start = if trailing_after_input {
        top_border_rows + input_rows + below_input_rows.saturating_sub(1)
    } else {
        top_border_rows + input_rows.saturating_sub(1)
    };

    // Position visual cursor on the right line/column inside the input area
    let before_cursor = &buf[..cursor];
    let cur_line_idx = before_cursor.matches('\n').count();
    let cur_col_chars = before_cursor
        .rsplit_once('\n')
        .map(|(_, tail)| tail.chars().count())
        .unwrap_or_else(|| before_cursor.chars().count());

    let mut rows_after_cursor_line: u16 = 0;
    for line in lines.iter().skip(cur_line_idx + 1) {
        let line_cols = prefix_chars + line.chars().count();
        rows_after_cursor_line += ((line_cols.max(1) - 1) / width) as u16 + 1;
    }
    let cur_line_total_cols = prefix_chars + lines[cur_line_idx].chars().count();
    let cur_line_rows = ((cur_line_total_cols.max(1) - 1) / width) as u16 + 1;
    let cur_row_in_line = ((prefix_chars + cur_col_chars) / width) as u16;
    let cur_col_in_row = ((prefix_chars + cur_col_chars) % width) as u16;

    let rows_up_from_bottom = below_input_rows
        + rows_after_cursor_line
        + cur_line_rows.saturating_sub(1 + cur_row_in_line);
    if rows_up_from_bottom > 0 {
        execute!(out, MoveUp(rows_up_from_bottom), MoveToColumn(cur_col_in_row))?;
    } else {
        execute!(out, MoveToColumn(cur_col_in_row))?;
    }

    *prev_rows = total_rows_below_start.saturating_sub(rows_up_from_bottom);
    out.flush()
}

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn clear_spinner_line(shown: &mut bool) {
    if *shown {
        let mut err = io::stderr().lock();
        let _ = execute!(err, MoveToColumn(0), Clear(ClearType::CurrentLine));
        let _ = err.flush();
        *shown = false;
    }
}

pub async fn render_tui_stream(mut rx: mpsc::UnboundedReceiver<Event>, show_spinner: bool) {
    let mut in_reasoning = false;
    let mut md = MarkdownStreamer::default();
    let mut waiting = show_spinner;
    let mut spinner_shown = false;
    let mut spinner_idx: usize = 0;
    let mut tick = tokio::time::interval(Duration::from_millis(80));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        let ev = if waiting {
            tokio::select! {
                maybe_ev = rx.recv() => match maybe_ev {
                    Some(ev) => ev,
                    None => break,
                },
                _ = tick.tick() => {
                    let frame = SPINNER_FRAMES[spinner_idx % SPINNER_FRAMES.len()];
                    spinner_idx = spinner_idx.wrapping_add(1);
                    let mut err = io::stderr().lock();
                    let _ = execute!(
                        err,
                        MoveToColumn(0),
                        Clear(ClearType::CurrentLine),
                        SetAttribute(Attribute::Dim),
                        Print(format!("  {frame} working…")),
                        SetAttribute(Attribute::Reset),
                    );
                    let _ = err.flush();
                    spinner_shown = true;
                    continue;
                }
            }
        } else {
            match rx.recv().await {
                Some(ev) => ev,
                None => break,
            }
        };

        clear_spinner_line(&mut spinner_shown);
        waiting = false;

        match ev {
            Event::ReasoningDelta { text } => {
                let mut err = io::stderr().lock();
                if !in_reasoning {
                    let _ = execute!(
                        err,
                        SetAttribute(Attribute::Dim),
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
                    let _ = execute!(err, SetAttribute(Attribute::Reset), Print("\n\n"));
                    in_reasoning = false;
                }
                md.push(&text);
            }
            Event::ToolCall {
                name, arguments, ..
            } => {
                if in_reasoning {
                    let mut err = io::stderr().lock();
                    let _ = execute!(err, SetAttribute(Attribute::Reset), Print("\n"));
                    in_reasoning = false;
                }
                md.flush_trailing();
                let cmd = arguments
                    .get("command")
                    .or_else(|| arguments.get("path"))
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
                let status_label = if exit_code == 0 {
                    format!("  {icon}")
                } else {
                    format!("  {icon} exit {exit_code}")
                };
                let _ = execute!(
                    err,
                    SetForegroundColor(color),
                    Print(status_label),
                    ResetColor,
                    SetAttribute(Attribute::Dim),
                    Print(format!(" · {duration_ms}ms{extra}\n")),
                    SetAttribute(Attribute::Reset),
                );
                waiting = show_spinner;
            }
            Event::Meter { .. } => {}
            Event::Done { .. } => {
                if in_reasoning {
                    let mut err = io::stderr().lock();
                    let _ = execute!(err, SetAttribute(Attribute::Reset), Print("\n"));
                    in_reasoning = false;
                }
                md.flush_trailing();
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
    clear_spinner_line(&mut spinner_shown);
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
    rewind_and_clear(&mut out, *prev_rows)?;

    let mut rows: u16 = 0;
    execute!(
        out,
        SetForegroundColor(Color::Cyan),
        Print(title),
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
