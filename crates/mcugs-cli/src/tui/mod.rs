use std::io::{self, IsTerminal};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use mcugs_core::jvm::format_bytes_human;
use mcugs_protocol::{LogEntry, LogStream, ServerInfo, ServerLogsResult, ServerState, exit_code};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, List, ListItem, ListState, Paragraph, Wrap};
use serde_json::json;

use crate::client::DaemonClient;
use crate::commands::status::format_duration;
use crate::{AppContext, CliError, CliResult};

struct TuiGuard;

impl TuiGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;
        Ok(Self)
    }
}

impl Drop for TuiGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

struct DashboardState {
    servers: Vec<ServerInfo>,
    selected: usize,
    logs: Vec<LogEntry>,
    input_mode: bool,
    input: String,
    notice: String,
}

impl DashboardState {
    fn new() -> Self {
        Self {
            servers: Vec::new(),
            selected: 0,
            logs: Vec::new(),
            input_mode: false,
            input: String::new(),
            notice: "按 s 启动 | x 停服 | r 重启 | b 备份 | i 输入命令 | q 退出".to_string(),
        }
    }

    fn selected_server(&self) -> Option<&ServerInfo> {
        self.servers.get(self.selected)
    }

    fn select_next(&mut self) {
        if !self.servers.is_empty() {
            self.selected = (self.selected + 1) % self.servers.len();
        }
    }

    fn select_prev(&mut self) {
        if !self.servers.is_empty() {
            if self.selected == 0 {
                self.selected = self.servers.len() - 1;
            } else {
                self.selected -= 1;
            }
        }
    }
}

/// Full-screen interactive multi-server management TUI (`mcugs ui`).
pub async fn run_ui(ctx: &AppContext) -> CliResult<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(CliError::new(
            exit_code::USAGE_OR_CONFIG_ERROR,
            "`mcugs ui` 需要交互式终端 (TTY)。非交互场景请使用 `mcugs ps --json`。",
        ));
    }

    let mut client = DaemonClient::connect(&ctx.paths.socket).await?;
    let mut app = DashboardState::new();
    refresh_state(&mut client, &mut app).await;

    let _guard = TuiGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    let mut last_refresh = Instant::now();

    loop {
        if last_refresh.elapsed() >= Duration::from_millis(800) {
            refresh_state(&mut client, &mut app).await;
            last_refresh = Instant::now();
        }

        terminal.draw(|f| draw_dashboard(f, &app, ctx.color))?;

        if event::poll(Duration::from_millis(60))?
            && let Event::Key(key) = event::read()?
        {
            if key.kind != KeyEventKind::Press {
                continue;
            }

            if app.input_mode {
                match key.code {
                    KeyCode::Esc => {
                        app.input_mode = false;
                        app.input.clear();
                    }
                    KeyCode::Enter => {
                        let cmd = app.input.trim().to_string();
                        app.input.clear();
                        app.input_mode = false;
                        if !cmd.is_empty()
                            && let Some(srv) = app.selected_server().map(|s| s.name.clone())
                        {
                            match client
                                .call_raw("server.stdin", json!({ "name": srv, "line": cmd }))
                                .await
                            {
                                Ok(_) => app.notice = format!("已发送命令到 {srv}: {cmd}"),
                                Err(e) => app.notice = format!("发送失败: {}", e.message),
                            }
                            refresh_state(&mut client, &mut app).await;
                            last_refresh = Instant::now();
                        }
                    }
                    KeyCode::Backspace => {
                        app.input.pop();
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        app.input.push(c);
                    }
                    _ => {}
                }
                continue;
            }

            match key.code {
                KeyCode::Char('q') => break,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break,
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                    app.select_next();
                    refresh_selected_logs(&mut client, &mut app).await;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    app.select_prev();
                    refresh_selected_logs(&mut client, &mut app).await;
                }
                KeyCode::Char('i') | KeyCode::Char(':') => {
                    if app.selected_server().is_some() {
                        app.input_mode = true;
                        app.input.clear();
                    }
                }
                KeyCode::Char('s') => {
                    if let Some(srv) = app.selected_server().map(|s| s.name.clone()) {
                        match client
                            .call_raw("server.start", json!({ "name": srv, "wait_ready": false }))
                            .await
                        {
                            Ok(_) => app.notice = format!("正在启动 {srv}..."),
                            Err(e) => app.notice = format!("启动失败: {}", e.message),
                        }
                        refresh_state(&mut client, &mut app).await;
                        last_refresh = Instant::now();
                    }
                }
                KeyCode::Char('x') => {
                    if let Some(srv) = app.selected_server().map(|s| s.name.clone()) {
                        app.notice = format!("正在优雅停服 {srv}...");
                        terminal.draw(|f| draw_dashboard(f, &app, ctx.color))?;
                        match client
                            .call_raw("server.stop", json!({ "name": srv, "force": false }))
                            .await
                        {
                            Ok(_) => app.notice = format!("已停止 {srv}"),
                            Err(e) => app.notice = format!("停服失败: {}", e.message),
                        }
                        refresh_state(&mut client, &mut app).await;
                        last_refresh = Instant::now();
                    }
                }
                KeyCode::Char('r') => {
                    if let Some(srv) = app.selected_server().map(|s| s.name.clone()) {
                        app.notice = format!("正在重启 {srv}...");
                        terminal.draw(|f| draw_dashboard(f, &app, ctx.color))?;
                        match client
                            .call_raw(
                                "server.restart",
                                json!({ "name": srv, "wait_ready": false }),
                            )
                            .await
                        {
                            Ok(_) => app.notice = format!("已触发重启 {srv}"),
                            Err(e) => app.notice = format!("重启失败: {}", e.message),
                        }
                        refresh_state(&mut client, &mut app).await;
                        last_refresh = Instant::now();
                    }
                }
                KeyCode::Char('b') => {
                    if let Some(srv) = app.selected_server().map(|s| s.name.clone()) {
                        app.notice = format!("正在对 {srv} 创建安全热备份...");
                        terminal.draw(|f| draw_dashboard(f, &app, ctx.color))?;
                        match client
                            .call_raw("backup.create", json!({ "name": srv }))
                            .await
                        {
                            Ok(v) => {
                                let fname = v
                                    .get("filename")
                                    .and_then(|f| f.as_str())
                                    .unwrap_or("archive");
                                app.notice = format!("备份完成: {fname}");
                            }
                            Err(e) => app.notice = format!("备份失败: {}", e.message),
                        }
                        refresh_state(&mut client, &mut app).await;
                        last_refresh = Instant::now();
                    }
                }
                _ => {}
            }
        }
    }

    Ok(())
}

async fn refresh_state(client: &mut DaemonClient, app: &mut DashboardState) {
    if let Ok(list) = client
        .call::<Vec<ServerInfo>>("server.list", json!({}))
        .await
    {
        app.servers = list;
        if app.selected >= app.servers.len() && !app.servers.is_empty() {
            app.selected = app.servers.len() - 1;
        }
    }
    refresh_selected_logs(client, app).await;
}

async fn refresh_selected_logs(client: &mut DaemonClient, app: &mut DashboardState) {
    let Some(srv) = app.selected_server().map(|s| s.name.clone()) else {
        app.logs.clear();
        return;
    };
    if let Ok(res) = client
        .call::<ServerLogsResult>(
            "server.logs",
            json!({ "name": srv, "lines": 80, "follow": false }),
        )
        .await
    {
        app.logs = res.entries;
    }
}

fn draw_dashboard(f: &mut ratatui::Frame<'_>, app: &DashboardState, use_color: bool) {
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(8), Constraint::Length(1)])
        .split(f.area());

    let main_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(26), Constraint::Min(30)])
        .split(root[0]);

    // Left panel: server list
    let items: Vec<ListItem<'_>> = if app.servers.is_empty() {
        vec![ListItem::new(" (暂无服务器)")]
    } else {
        app.servers
            .iter()
            .map(|s| {
                let (dot, color) = match s.status {
                    ServerState::Running => ("●", Color::Green),
                    ServerState::Starting | ServerState::Stopping => ("◐", Color::Yellow),
                    ServerState::Crashed => ("✗", Color::Red),
                    ServerState::Stopped => ("○", Color::DarkGray),
                };
                let style = if use_color {
                    Style::default().fg(color)
                } else {
                    Style::default()
                };
                ListItem::new(Line::from(vec![
                    Span::styled(format!(" {dot} "), style),
                    Span::raw(s.name.as_str()),
                ]))
            })
            .collect()
    };

    let mut list_state = ListState::default();
    if !app.servers.is_empty() {
        list_state.select(Some(app.selected));
    }

    let highlight = if use_color {
        Style::default()
            .bg(Color::Blue)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::REVERSED)
    };

    let server_list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(" 服务器列表 "))
        .highlight_style(highlight);
    f.render_stateful_widget(server_list, main_cols[0], &mut list_state);

    // Right column: Top metrics + Bottom logs & command input
    let right_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(7),
            Constraint::Min(5),
            Constraint::Length(3),
        ])
        .split(main_cols[1]);

    // Top-right: server metrics
    if let Some(s) = app.selected_server() {
        let info_block = Block::default()
            .borders(Borders::ALL)
            .title(format!(" 实例概览: {} ", s.name));
        let inner = info_block.inner(right_rows[0]);
        f.render_widget(info_block, right_rows[0]);

        let metric_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Length(2)])
            .split(inner);

        let pid_s = s.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into());
        let cpu_s = s
            .cpu_percent
            .map(|c| format!("{c:.1}%"))
            .unwrap_or_else(|| "-".into());
        let up_s = s
            .uptime_secs
            .map(format_duration)
            .unwrap_or_else(|| "-".into());
        let players_s = match (s.players_online, s.players_max) {
            (Some(on), Some(max)) => format!("{on}/{max}"),
            _ => "-".into(),
        };

        let meta_lines = vec![
            Line::from(format!(
                "状态: {}   PID: {}   核心: {} {}",
                s.status, pid_s, s.core_kind, s.mc_version
            )),
            Line::from(format!(
                "CPU: {}   运行时长: {}   在线玩家: {}   重启次数: {}",
                cpu_s, up_s, players_s, s.restart_count
            )),
        ];
        f.render_widget(Paragraph::new(meta_lines), metric_rows[0]);

        let rss = s.memory_rss_bytes.unwrap_or(0);
        let ratio = if s.memory_max_bytes > 0 {
            (rss as f64 / s.memory_max_bytes as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let label = format!(
            "内存 RSS: {} / 上限 {}",
            format_bytes_human(rss),
            format_bytes_human(s.memory_max_bytes)
        );
        let gauge_style = if use_color {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default()
        };
        let gauge = Gauge::default()
            .gauge_style(gauge_style)
            .ratio(ratio)
            .label(label);
        f.render_widget(gauge, metric_rows[1]);
    } else {
        let empty = Paragraph::new("暂无选中服务器，请先运行 `mcugs init` 创建服务器。")
            .block(Block::default().borders(Borders::ALL).title(" 实例概览 "));
        f.render_widget(empty, right_rows[0]);
    }

    // Middle-right: live logs
    let log_height = right_rows[1].height.saturating_sub(2) as usize;
    let start = app.logs.len().saturating_sub(log_height.max(1));
    let log_lines: Vec<Line<'_>> = app
        .logs
        .iter()
        .skip(start)
        .map(|entry| {
            let style = if !use_color {
                Style::default()
            } else {
                match entry.stream {
                    LogStream::Stderr => Style::default().fg(Color::Red),
                    LogStream::System => Style::default().fg(Color::Cyan),
                    LogStream::Stdout => Style::default(),
                }
            };
            Line::from(Span::styled(entry.line.as_str(), style))
        })
        .collect();

    let logs_widget = Paragraph::new(log_lines)
        .block(Block::default().borders(Borders::ALL).title(" 实时日志 "))
        .wrap(Wrap { trim: false });
    f.render_widget(logs_widget, right_rows[1]);

    // Bottom-right: inline command box
    let input_title = if app.input_mode {
        " 命令输入 [输入模式: Enter 发送, Esc 取消] "
    } else {
        " 命令输入 [按 i 进入输入模式] "
    };
    let input_text = if app.input_mode {
        format!("> {}", app.input)
    } else {
        app.notice.clone()
    };
    let input_widget =
        Paragraph::new(input_text).block(Block::default().borders(Borders::ALL).title(input_title));
    f.render_widget(input_widget, right_rows[2]);

    if app.input_mode {
        let cursor_x = (right_rows[2].x + 3 + app.input.chars().count() as u16)
            .min(right_rows[2].x + right_rows[2].width.saturating_sub(2));
        f.set_cursor_position((cursor_x, right_rows[2].y + 1));
    }

    // Footer bar
    let footer_style = if use_color {
        Style::default().bg(Color::DarkGray).fg(Color::White)
    } else {
        Style::default().add_modifier(Modifier::REVERSED)
    };
    let footer = Paragraph::new(
        " [↑/↓] 切换实例  [s] 启动  [x] 停服  [r] 重启  [b] 热备份  [i] 发送命令  [q] 退出 ",
    )
    .style(footer_style);
    f.render_widget(footer, root[1]);
}
