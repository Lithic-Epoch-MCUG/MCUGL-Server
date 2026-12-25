use std::collections::VecDeque;
use std::io::{self, IsTerminal};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use mcugs_protocol::{DaemonEvent, LogStream, ServerFrame, ServerState, exit_code};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use serde_json::json;
use tokio::sync::mpsc;

use crate::client::{DaemonClient, write_request_to_half};
use crate::{AppContext, CliError, CliResult};

const MAX_DISPLAY_LINES: usize = 3000;

struct AttachState {
    server_name: String,
    status: ServerState,
    pid: Option<u32>,
    logs: VecDeque<(LogStream, String)>,
    scroll_offset_from_bottom: usize,
    input: String,
    cursor_byte_idx: usize,
    history: Vec<String>,
    history_idx: Option<usize>,
    status_notice: Option<String>,
}

impl AttachState {
    fn new(server_name: String, status: ServerState, pid: Option<u32>) -> Self {
        Self {
            server_name,
            status,
            pid,
            logs: VecDeque::with_capacity(MAX_DISPLAY_LINES),
            scroll_offset_from_bottom: 0,
            input: String::new(),
            cursor_byte_idx: 0,
            history: Vec::new(),
            history_idx: None,
            status_notice: None,
        }
    }

    fn push_log(&mut self, stream: LogStream, line: String) {
        if self.logs.len() >= MAX_DISPLAY_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back((stream, line));
        if self.scroll_offset_from_bottom > 0 {
            self.scroll_offset_from_bottom =
                (self.scroll_offset_from_bottom + 1).min(self.logs.len());
        }
    }

    fn insert_char(&mut self, c: char) {
        self.input.insert(self.cursor_byte_idx, c);
        self.cursor_byte_idx += c.len_utf8();
        self.history_idx = None;
    }

    fn backspace(&mut self) {
        if self.cursor_byte_idx == 0 {
            return;
        }
        let prev = self.input[..self.cursor_byte_idx]
            .char_indices()
            .next_back()
            .map(|(idx, _)| idx)
            .unwrap_or(0);
        self.input.drain(prev..self.cursor_byte_idx);
        self.cursor_byte_idx = prev;
        self.history_idx = None;
    }

    fn delete_char(&mut self) {
        if self.cursor_byte_idx >= self.input.len() {
            return;
        }
        let next = self.input[self.cursor_byte_idx..]
            .char_indices()
            .nth(1)
            .map(|(off, _)| self.cursor_byte_idx + off)
            .unwrap_or(self.input.len());
        self.input.drain(self.cursor_byte_idx..next);
        self.history_idx = None;
    }

    fn move_left(&mut self) {
        if self.cursor_byte_idx == 0 {
            return;
        }
        self.cursor_byte_idx = self.input[..self.cursor_byte_idx]
            .char_indices()
            .next_back()
            .map(|(idx, _)| idx)
            .unwrap_or(0);
    }

    fn move_right(&mut self) {
        if self.cursor_byte_idx >= self.input.len() {
            return;
        }
        self.cursor_byte_idx = self.input[self.cursor_byte_idx..]
            .char_indices()
            .nth(1)
            .map(|(off, _)| self.cursor_byte_idx + off)
            .unwrap_or(self.input.len());
    }

    fn history_up(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let new_idx = match self.history_idx {
            None => self.history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_idx = Some(new_idx);
        self.input = self.history[new_idx].clone();
        self.cursor_byte_idx = self.input.len();
    }

    fn history_down(&mut self) {
        let Some(idx) = self.history_idx else {
            return;
        };
        if idx + 1 >= self.history.len() {
            self.history_idx = None;
            self.input.clear();
            self.cursor_byte_idx = 0;
        } else {
            let next = idx + 1;
            self.history_idx = Some(next);
            self.input = self.history[next].clone();
            self.cursor_byte_idx = self.input.len();
        }
    }

    fn take_command(&mut self) -> Option<String> {
        let cmd = self.input.trim().to_string();
        self.input.clear();
        self.cursor_byte_idx = 0;
        self.history_idx = None;
        if cmd.is_empty() {
            return None;
        }
        if self.history.last().is_none_or(|last| last != &cmd) {
            self.history.push(cmd.clone());
        }
        Some(cmd)
    }
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

/// Interactive split-pane console (`mcugs attach <name>`).
/// Top pane streams logs without ever corrupting the fixed bottom input line.
/// Press `Ctrl+]` to cleanly detach while leaving the server running in the daemon.
pub async fn run_attach(ctx: &AppContext, name: &str, history_lines: usize) -> CliResult<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(CliError::new(
            exit_code::USAGE_OR_CONFIG_ERROR,
            "`mcugs attach` 需要交互式终端 (TTY)。非交互场景请使用 `mcugs logs -f` 或 `mcugs exec`。",
        ));
    }

    let mut client = DaemonClient::connect(&ctx.paths.socket).await?;
    let init_val = client
        .call_raw(
            "server.attach",
            json!({ "name": name, "history_lines": history_lines }),
        )
        .await?;

    let status: ServerState = init_val
        .get("status")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(ServerState::Stopped);
    let pid = init_val
        .get("pid")
        .and_then(|v| v.as_u64())
        .map(|p| p as u32);

    let (mut reader, mut writer) = client.into_parts();
    let (frame_tx, mut frame_rx) = mpsc::channel::<ServerFrame>(512);

    let reader_task = tokio::spawn(async move {
        while let Ok(Some(line)) = reader.next_line().await {
            if let Ok(frame) = serde_json::from_str::<ServerFrame>(&line)
                && frame_tx.send(frame).await.is_err()
            {
                break;
            }
        }
    });

    let _guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    let mut app = AttachState::new(name.to_string(), status, pid);

    loop {
        // Drain all available incoming daemon frames without blocking rendering.
        while let Ok(frame) = frame_rx.try_recv() {
            match frame {
                ServerFrame::Event(DaemonEvent::Log { stream, line, .. }) => {
                    app.push_log(stream, line);
                }
                ServerFrame::Event(DaemonEvent::Status { status, pid, .. }) => {
                    app.status = status;
                    app.pid = pid;
                }
                ServerFrame::Event(DaemonEvent::Eof { .. }) => {
                    app.status_notice = Some("日志流已结束".to_string());
                }
                ServerFrame::Response(resp) => {
                    if !resp.ok
                        && let Some(err) = resp.error
                    {
                        app.status_notice = Some(err.message);
                    }
                }
            }
        }

        terminal.draw(|f| draw_attach_ui(f, &app, ctx.color))?;

        // Poll terminal input with short timeout so incoming logs render smoothly.
        if event::poll(Duration::from_millis(30))?
            && let Event::Key(key) = event::read()?
        {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            // Ctrl+] is the detach shortcut (0x1d / Char(']') with CONTROL).
            if (key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char(']') | KeyCode::Char('5')))
                || key.code == KeyCode::Char('\x1d')
            {
                break;
            }

            match key.code {
                KeyCode::Enter => {
                    app.status_notice = None;
                    if let Some(cmd) = app.take_command() {
                        app.scroll_offset_from_bottom = 0;
                        if let Err(err) = write_request_to_half(
                            &mut writer,
                            "server.stdin",
                            json!({ "name": name, "line": cmd }),
                        )
                        .await
                        {
                            app.status_notice = Some(err.message);
                        }
                    }
                }
                KeyCode::Backspace => app.backspace(),
                KeyCode::Delete => app.delete_char(),
                KeyCode::Left => app.move_left(),
                KeyCode::Right => app.move_right(),
                KeyCode::Home => app.cursor_byte_idx = 0,
                KeyCode::End => app.cursor_byte_idx = app.input.len(),
                KeyCode::Up => app.history_up(),
                KeyCode::Down => app.history_down(),
                KeyCode::PageUp => {
                    app.scroll_offset_from_bottom =
                        (app.scroll_offset_from_bottom + 10).min(app.logs.len());
                }
                KeyCode::PageDown => {
                    app.scroll_offset_from_bottom =
                        app.scroll_offset_from_bottom.saturating_sub(10);
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    app.status_notice =
                        Some("提示: 按 Ctrl+] 无损脱离控制台（不会停止服务器）".to_string());
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    app.insert_char(c);
                }
                _ => {}
            }
        }
    }

    reader_task.abort();
    drop(_guard);
    println!("已从服务器 '{}' 控制台脱离（服务器继续在后台运行）。", name);
    Ok(())
}

fn draw_attach_ui(f: &mut ratatui::Frame<'_>, app: &AttachState, use_color: bool) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(3),
        ])
        .split(f.area());

    // Log pane
    let log_height = chunks[0].height.saturating_sub(2) as usize;
    let total = app.logs.len();
    let end = total.saturating_sub(app.scroll_offset_from_bottom);
    let start = end.saturating_sub(log_height.max(1));

    let lines: Vec<Line<'_>> = app
        .logs
        .iter()
        .skip(start)
        .take(end.saturating_sub(start))
        .map(|(stream, text)| {
            let style = if !use_color {
                Style::default()
            } else {
                match stream {
                    LogStream::Stderr => Style::default().fg(Color::Red),
                    LogStream::System => Style::default().fg(Color::Cyan),
                    LogStream::Stdout => {
                        if text.contains("ERROR") || text.contains("FATAL") {
                            Style::default().fg(Color::Red)
                        } else if text.contains("WARN") {
                            Style::default().fg(Color::Yellow)
                        } else {
                            Style::default()
                        }
                    }
                }
            };
            Line::from(Span::styled(text.as_str(), style))
        })
        .collect();

    let log_title = if app.scroll_offset_from_bottom > 0 {
        format!(
            " {} 控制台日志 (向上滚动 {} 行，按 PgDn 回到最新) ",
            app.server_name, app.scroll_offset_from_bottom
        )
    } else {
        format!(" {} 控制台日志 ", app.server_name)
    };

    let logs_widget = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).title(log_title))
        .wrap(Wrap { trim: false });
    f.render_widget(logs_widget, chunks[0]);

    // Status bar
    let pid_text = app
        .pid
        .map(|p| format!("PID {p}"))
        .unwrap_or_else(|| "无进程".to_string());
    let status_bar_text = if let Some(ref notice) = app.status_notice {
        format!(
            " [{} | {} | {}] {} | Ctrl+] 脱离 ",
            app.server_name, app.status, pid_text, notice
        )
    } else {
        format!(
            " [{} | {} | {}] Enter 发送命令 | ↑/↓ 历史 | PgUp/PgDn 滚屏 | Ctrl+] 脱离 ",
            app.server_name, app.status, pid_text
        )
    };

    let status_style = if use_color {
        Style::default()
            .bg(Color::DarkGray)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::REVERSED)
    };
    f.render_widget(
        Paragraph::new(status_bar_text).style(status_style),
        chunks[1],
    );

    // Fixed bottom input bar
    let prompt = format!("> {}", app.input);
    let input_widget = Paragraph::new(prompt).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" 命令输入 (固定底栏，不被日志刷屏打断) "),
    );
    f.render_widget(input_widget, chunks[2]);

    // Place terminal cursor accurately in input box (counting chars for unicode).
    let prefix_cols = 2u16; // "> "
    let input_cols = app.input[..app.cursor_byte_idx].chars().count() as u16;
    let cursor_x = (chunks[2].x + 1 + prefix_cols + input_cols)
        .min(chunks[2].x + chunks[2].width.saturating_sub(2));
    let cursor_y = chunks[2].y + 1;
    f.set_cursor_position((cursor_x, cursor_y));
}
