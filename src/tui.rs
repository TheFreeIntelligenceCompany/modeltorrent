//! Persistent, keyboard-driven terminal UI (`modeltorrent tui` / `modeltorrent top`)
//! for monitoring and controlling OpenWeight AI/ML model torrents on a running daemon.

use std::collections::VecDeque;
use std::io::{self, IsTerminal, Stdout};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, Gauge, Paragraph, Row, Sparkline, Table, TableState, Wrap,
};
use ratatui::{Frame, Terminal};

use crate::daemon::{DaemonAddRequest, DaemonClient, DaemonStatus, DaemonTorrentInfo};
use crate::error::AppError;
use crate::ui::{format_bytes, format_speed};

const MAX_HISTORY: usize = 60;

// Palette — crisp dark-native colors that stay legible on both dark and light terminals.
const C_BRAND: Color = Color::Cyan;
const C_LIVE: Color = Color::Green;
const C_DOWN: Color = Color::LightCyan;
const C_UP: Color = Color::Magenta;
const C_WARN: Color = Color::Yellow;
const C_ERR: Color = Color::Red;
const C_MUTED: Color = Color::DarkGray;
const C_ACCENT: Color = Color::Blue;

/// Configuration options for launching the persistent TUI.
#[derive(Debug, Clone)]
pub struct TuiOptions {
    pub daemon_url: String,
    pub refresh_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Id,
    Name,
    Progress,
    Download,
    Upload,
    Peers,
}

impl SortBy {
    fn next(self) -> Self {
        match self {
            Self::Id => Self::Download,
            Self::Download => Self::Upload,
            Self::Upload => Self::Progress,
            Self::Progress => Self::Peers,
            Self::Peers => Self::Name,
            Self::Name => Self::Id,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Id => "ID",
            Self::Name => "Name",
            Self::Progress => "Progress",
            Self::Download => "Down",
            Self::Upload => "Up",
            Self::Peers => "Peers",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum InputMode {
    Normal,
    Filter,
    AddTorrent { input: String, overwrite: bool },
    Help,
}

struct Toast {
    message: String,
    is_error: bool,
    until: Instant,
}

struct AppState {
    daemon_url: String,
    status: Option<DaemonStatus>,
    last_error: Option<String>,
    connected: bool,
    table_state: TableState,
    sort_by: SortBy,
    filter: String,
    mode: InputMode,
    down_history: VecDeque<u64>,
    up_history: VecDeque<u64>,
    peak_down_bps: u64,
    peak_up_bps: u64,
    toast: Option<Toast>,
}

impl AppState {
    fn new(daemon_url: String) -> Self {
        let mut table_state = TableState::default();
        table_state.select(Some(0));
        Self {
            daemon_url,
            status: None,
            last_error: None,
            connected: false,
            table_state,
            sort_by: SortBy::Id,
            filter: String::new(),
            mode: InputMode::Normal,
            down_history: VecDeque::from(vec![0; MAX_HISTORY]),
            up_history: VecDeque::from(vec![0; MAX_HISTORY]),
            peak_down_bps: 0,
            peak_up_bps: 0,
            toast: None,
        }
    }

    fn set_toast(&mut self, message: impl Into<String>, is_error: bool) {
        self.toast = Some(Toast {
            message: message.into(),
            is_error,
            until: Instant::now() + Duration::from_secs(4),
        });
    }

    fn clear_expired_toast(&mut self) {
        if let Some(t) = &self.toast {
            if Instant::now() >= t.until {
                self.toast = None;
            }
        }
    }

    fn update_status(&mut self, status: DaemonStatus) {
        let total_down: u64 = status.torrents.iter().map(|t| t.stats.download_bps).sum();
        let total_up: u64 = status.torrents.iter().map(|t| t.stats.upload_bps).sum();

        if self.down_history.len() >= MAX_HISTORY {
            self.down_history.pop_front();
        }
        self.down_history.push_back(total_down / 1024); // KiB/s for sparkline scaling
        if total_down > self.peak_down_bps {
            self.peak_down_bps = total_down;
        }

        if self.up_history.len() >= MAX_HISTORY {
            self.up_history.pop_front();
        }
        self.up_history.push_back(total_up / 1024);
        if total_up > self.peak_up_bps {
            self.peak_up_bps = total_up;
        }

        self.status = Some(status);
        self.connected = true;
        self.last_error = None;
        self.clamp_selection();
    }

    fn record_disconnect(&mut self, err: String) {
        self.connected = false;
        self.last_error = Some(err);
    }

    fn visible_torrents(&self) -> Vec<&DaemonTorrentInfo> {
        let Some(status) = &self.status else {
            return Vec::new();
        };
        let q = self.filter.trim().to_ascii_lowercase();
        let mut items: Vec<&DaemonTorrentInfo> = status
            .torrents
            .iter()
            .filter(|t| {
                if q.is_empty() {
                    return true;
                }
                let name = display_name(t).to_ascii_lowercase();
                name.contains(&q)
                    || t.infohash.to_ascii_lowercase().contains(&q)
                    || t.stats.state.to_ascii_lowercase().contains(&q)
            })
            .collect();

        match self.sort_by {
            SortBy::Id => items.sort_by_key(|t| t.id),
            SortBy::Name => items.sort_by_key(|t| display_name(t).to_ascii_lowercase()),
            SortBy::Progress => items.sort_by(|a, b| {
                progress_ratio(b)
                    .partial_cmp(&progress_ratio(a))
                    .unwrap_or(std::cmp::Ordering::Equal)
            }),
            SortBy::Download => items.sort_by(|a, b| b.stats.download_bps.cmp(&a.stats.download_bps)),
            SortBy::Upload => items.sort_by(|a, b| b.stats.upload_bps.cmp(&a.stats.upload_bps)),
            SortBy::Peers => items.sort_by(|a, b| b.stats.live_peers.cmp(&a.stats.live_peers)),
        }
        items
    }

    fn clamp_selection(&mut self) {
        let len = self.visible_torrents().len();
        if len == 0 {
            self.table_state.select(None);
        } else {
            let cur = self.table_state.selected().unwrap_or(0);
            self.table_state.select(Some(cur.min(len - 1)));
        }
    }

    fn selected_torrent(&self) -> Option<&DaemonTorrentInfo> {
        let items = self.visible_torrents();
        let idx = self.table_state.selected()?;
        items.get(idx).copied()
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.visible_torrents().len();
        if len == 0 {
            self.table_state.select(None);
            return;
        }
        let cur = self.table_state.selected().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, (len - 1) as isize) as usize;
        self.table_state.select(Some(next));
    }
}

/// RAII guard that always restores raw mode and alternate screen on drop (including panics).
struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn init() -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend)?;
        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

/// Derive a clean human-readable model name from a `DaemonTorrentInfo`.
pub fn display_name(t: &DaemonTorrentInfo) -> String {
    if !t.name.is_empty() && !t.name.starts_with("magnet:") {
        return t.name.clone();
    }
    if let Some(folder_name) = t.output_folder.file_name().and_then(|s| s.to_str()) {
        if !folder_name.is_empty() && folder_name != "." && folder_name != "/" {
            return folder_name.to_string();
        }
    }
    if let Some(dn) = extract_magnet_dn(&t.magnet_uri) {
        return dn;
    }
    format!("torrent-{}", &t.infohash[..t.infohash.len().min(10)])
}

fn extract_magnet_dn(magnet: &str) -> Option<String> {
    let query = magnet.split_once('?')?.1;
    for pair in query.split('&') {
        if let Some(val) = pair.strip_prefix("dn=") {
            if !val.is_empty() {
                return Some(val.replace('+', " ").replace("%20", " "));
            }
        }
    }
    None
}

fn progress_ratio(t: &DaemonTorrentInfo) -> f64 {
    if t.stats.finished {
        return 1.0;
    }
    if t.stats.total_bytes == 0 {
        return 0.0;
    }
    (t.stats.progress_bytes as f64 / t.stats.total_bytes as f64).clamp(0.0, 1.0)
}

fn format_eta(t: &DaemonTorrentInfo) -> String {
    if t.stats.finished {
        return "done".to_string();
    }
    if t.stats.download_bps == 0 || t.stats.total_bytes <= t.stats.progress_bytes {
        return "—".to_string();
    }
    let rem = t.stats.total_bytes - t.stats.progress_bytes;
    let secs = rem / t.stats.download_bps;
    format_duration(secs)
}

fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else if secs < 86_400 {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}d {:02}h", secs / 86_400, (secs % 86_400) / 3600)
    }
}

fn unicode_bar(ratio: f64, width: usize) -> String {
    let filled = ((ratio.clamp(0.0, 1.0)) * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    format!(
        "{}{} {:5.1}%",
        "█".repeat(filled),
        "░".repeat(empty),
        ratio * 100.0
    )
}

fn state_badge(t: &DaemonTorrentInfo) -> (&'static str, Color) {
    if t.stats.error.is_some() {
        return ("ERR", C_ERR);
    }
    match t.stats.state.as_str() {
        "paused" => ("PAUSE", C_WARN),
        "initializing" => ("INIT", C_ACCENT),
        "live" if t.stats.finished => ("SEED", C_LIVE),
        "live" => ("DOWN", C_DOWN),
        _ => ("...", C_MUTED),
    }
}

/// Launch the persistent ModelTorrent TUI connected to `opts.daemon_url`.
pub async fn run_tui(opts: TuiOptions) -> Result<()> {
    if !io::stdout().is_terminal() {
        return Err(AppError::usage(
            "`modeltorrent tui` requires an interactive terminal (TTY); use `modeltorrent daemon status --json` for scripts and agents",
        )
        .into());
    }

    let client = DaemonClient::new(&opts.daemon_url)?;
    let mut guard = TerminalGuard::init()?;
    let mut app = AppState::new(opts.daemon_url.clone());

    let refresh_interval = Duration::from_millis(opts.refresh_ms.clamp(250, 10_000));
    let mut last_poll = Instant::now() - refresh_interval;

    loop {
        app.clear_expired_toast();

        if last_poll.elapsed() >= refresh_interval {
            match client.status().await {
                Ok(status) => app.update_status(status),
                Err(e) => app.record_disconnect(e.to_string()),
            }
            last_poll = Instant::now();
        }

        guard.terminal.draw(|f| draw_ui(f, &mut app))?;

        // Poll keyboard events with a short tick so UI stays snappy.
        let poll_wait = Duration::from_millis(80);
        if event::poll(poll_wait)? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    break;
                }

                match &mut app.mode {
                    InputMode::Help => match key.code {
                        KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter => {
                            app.mode = InputMode::Normal;
                        }
                        _ => {}
                    },
                    InputMode::Filter => match key.code {
                        KeyCode::Esc => {
                            app.filter.clear();
                            app.mode = InputMode::Normal;
                            app.clamp_selection();
                        }
                        KeyCode::Enter => {
                            app.mode = InputMode::Normal;
                            app.clamp_selection();
                        }
                        KeyCode::Backspace => {
                            app.filter.pop();
                            app.clamp_selection();
                        }
                        KeyCode::Char(c) => {
                            app.filter.push(c);
                            app.clamp_selection();
                        }
                        _ => {}
                    },
                    InputMode::AddTorrent { input, overwrite } => match key.code {
                        KeyCode::Esc => {
                            app.mode = InputMode::Normal;
                        }
                        KeyCode::Tab => {
                            *overwrite = !*overwrite;
                        }
                        KeyCode::Backspace => {
                            input.pop();
                        }
                        KeyCode::Char(c) => {
                            input.push(c);
                        }
                        KeyCode::Enter => {
                            let src = input.trim().to_string();
                            let ow = *overwrite;
                            app.mode = InputMode::Normal;
                            if !src.is_empty() {
                                app.set_toast("Adding OpenWeight model torrent…", false);
                                guard.terminal.draw(|f| draw_ui(f, &mut app))?;
                                let req = DaemonAddRequest {
                                    source: src,
                                    hub_url: None,
                                    only_files_regex: None,
                                    peers: Vec::new(),
                                    overwrite: ow,
                                };
                                match client.add_torrent(&req).await {
                                    Ok(resp) => {
                                        let name = display_name(&resp.torrent);
                                        app.set_toast(
                                            format!("Queued [{}] {name}", resp.torrent.id),
                                            false,
                                        );
                                        last_poll = Instant::now() - refresh_interval;
                                    }
                                    Err(e) => {
                                        app.set_toast(format!("Add failed: {e}"), true);
                                    }
                                }
                            }
                        }
                        _ => {}
                    },
                    InputMode::Normal => match key.code {
                        KeyCode::Char('q') => break,
                        KeyCode::Char('?') => app.mode = InputMode::Help,
                        KeyCode::Char('/') | KeyCode::Char('f') => app.mode = InputMode::Filter,
                        KeyCode::Char('a') => {
                            app.mode = InputMode::AddTorrent {
                                input: String::new(),
                                overwrite: true,
                            };
                        }
                        KeyCode::Char('s') => {
                            app.sort_by = app.sort_by.next();
                            app.set_toast(format!("Sorted by {}", app.sort_by.label()), false);
                        }
                        KeyCode::Down | KeyCode::Char('j') => app.move_selection(1),
                        KeyCode::Up | KeyCode::Char('k') => app.move_selection(-1),
                        KeyCode::PageDown => app.move_selection(8),
                        KeyCode::PageUp => app.move_selection(-8),
                        KeyCode::Home | KeyCode::Char('g') => {
                            if !app.visible_torrents().is_empty() {
                                app.table_state.select(Some(0));
                            }
                        }
                        KeyCode::End | KeyCode::Char('G') => {
                            let len = app.visible_torrents().len();
                            if len > 0 {
                                app.table_state.select(Some(len - 1));
                            }
                        }
                        KeyCode::Char(' ') | KeyCode::Char('p') => {
                            if let Some(sel) = app.selected_torrent().cloned() {
                                let is_paused = sel.stats.state == "paused";
                                let res = if is_paused {
                                    client.resume(sel.id).await
                                } else {
                                    client.pause(sel.id).await
                                };
                                match res {
                                    Ok(_) => {
                                        let verb = if is_paused { "Resumed" } else { "Paused" };
                                        app.set_toast(
                                            format!("{verb} [{}] {}", sel.id, display_name(&sel)),
                                            false,
                                        );
                                        last_poll = Instant::now() - refresh_interval;
                                    }
                                    Err(e) => app.set_toast(format!("Action failed: {e}"), true),
                                }
                            }
                        }
                        KeyCode::Char('r') => match client.rescan().await {
                            Ok(resp) => {
                                app.set_toast(
                                    format!(
                                        "Rescanned: {} new ({} total)",
                                        resp.newly_seeded.len(),
                                        resp.total_torrents
                                    ),
                                    false,
                                );
                                last_poll = Instant::now() - refresh_interval;
                            }
                            Err(e) => app.set_toast(format!("Rescan failed: {e}"), true),
                        },
                        KeyCode::Esc => {
                            if !app.filter.is_empty() {
                                app.filter.clear();
                                app.clamp_selection();
                            }
                        }
                        _ => {}
                    },
                }
            }
        }
    }

    Ok(())
}

fn draw_ui(f: &mut Frame, app: &mut AppState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header
            Constraint::Length(5), // Sparklines + aggregate gauge
            Constraint::Min(8),    // Torrents table
            Constraint::Length(8), // Selected torrent inspector
            Constraint::Length(1), // Footer keybinds / toast
        ])
        .split(f.area());

    draw_header(f, chunks[0], app);
    draw_telemetry(f, chunks[1], app);
    draw_table(f, chunks[2], app);
    draw_inspector(f, chunks[3], app);
    draw_footer(f, chunks[4], app);

    match &app.mode {
        InputMode::AddTorrent { input, overwrite } => {
            draw_add_modal(f, input, *overwrite);
        }
        InputMode::Help => {
            draw_help_modal(f);
        }
        _ => {}
    }
}

fn draw_header(f: &mut Frame, area: Rect, app: &AppState) {
    let (dot, dot_color, state_label) = if app.connected {
        ("●", C_LIVE, "LIVE")
    } else {
        ("○", C_WARN, "RECONNECTING")
    };

    let (uptime, port, dir, count, seeding, down_bps, up_bps, live_peers) =
        if let Some(s) = &app.status {
            let seeding = s.torrents.iter().filter(|t| t.stats.finished).count();
            let down: u64 = s.torrents.iter().map(|t| t.stats.download_bps).sum();
            let up: u64 = s.torrents.iter().map(|t| t.stats.upload_bps).sum();
            let peers: u32 = s.torrents.iter().map(|t| t.stats.live_peers).sum();
            (
                format_duration(s.uptime_secs),
                s.bt_listen_port
                    .map(|p| format!(":{p}"))
                    .unwrap_or_else(|| "—".into()),
                s.models_dir.display().to_string(),
                s.torrents.len(),
                seeding,
                down,
                up,
                peers,
            )
        } else {
            ("—".into(), "—".into(), app.daemon_url.clone(), 0, 0, 0, 0, 0)
        };

    let line = Line::from(vec![
        Span::styled(
            " ◆ ModelTorrent ",
            Style::default().fg(C_BRAND).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("{dot} {state_label} "), Style::default().fg(dot_color)),
        Span::styled("│ ", Style::default().fg(C_MUTED)),
        Span::raw(format!("{count} models ({seeding} seeding) ")),
        Span::styled("│ ", Style::default().fg(C_MUTED)),
        Span::styled(format!("↓ {} ", format_speed(down_bps)), Style::default().fg(C_DOWN)),
        Span::styled(format!("↑ {} ", format_speed(up_bps)), Style::default().fg(C_UP)),
        Span::styled("│ ", Style::default().fg(C_MUTED)),
        Span::raw(format!("peers {live_peers} ")),
        Span::styled("│ ", Style::default().fg(C_MUTED)),
        Span::styled(format!("up {uptime}  bt{port}  {dir}"), Style::default().fg(C_MUTED)),
    ]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if app.connected { C_BRAND } else { C_WARN }))
        .title(" OpenWeight Swarm ");
    f.render_widget(Paragraph::new(line).block(block), area);
}

fn draw_telemetry(f: &mut Frame, area: Rect, app: &AppState) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(38),
            Constraint::Percentage(38),
            Constraint::Percentage(24),
        ])
        .split(area);

    let (cur_down, cur_up, done_bytes, total_bytes, uploaded_bytes) = if let Some(s) = &app.status {
        (
            s.torrents.iter().map(|t| t.stats.download_bps).sum::<u64>(),
            s.torrents.iter().map(|t| t.stats.upload_bps).sum::<u64>(),
            s.torrents.iter().map(|t| t.stats.progress_bytes).sum::<u64>(),
            s.torrents.iter().map(|t| t.stats.total_bytes).sum::<u64>(),
            s.torrents.iter().map(|t| t.stats.uploaded_bytes).sum::<u64>(),
        )
    } else {
        (0, 0, 0, 0, 0)
    };

    let down_data: Vec<u64> = app.down_history.iter().copied().collect();
    let down_spark = Sparkline::default()
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(C_MUTED))
                .title(format!(
                    " ↓ {} (peak {}) ",
                    format_speed(cur_down),
                    format_speed(app.peak_down_bps)
                )),
        )
        .data(&down_data)
        .style(Style::default().fg(C_DOWN));
    f.render_widget(down_spark, cols[0]);

    let up_data: Vec<u64> = app.up_history.iter().copied().collect();
    let up_spark = Sparkline::default()
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(C_MUTED))
                .title(format!(
                    " ↑ {} (peak {}) ",
                    format_speed(cur_up),
                    format_speed(app.peak_up_bps)
                )),
        )
        .data(&up_data)
        .style(Style::default().fg(C_UP));
    f.render_widget(up_spark, cols[1]);

    let ratio = if total_bytes > 0 {
        (done_bytes as f64 / total_bytes as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let gauge = Gauge::default()
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(C_MUTED))
                .title(format!(" Total (↑ {}) ", format_bytes(uploaded_bytes))),
        )
        .gauge_style(Style::default().fg(C_LIVE))
        .ratio(ratio)
        .label(format!(
            "{} / {} ({:.1}%)",
            format_bytes(done_bytes),
            format_bytes(total_bytes),
            ratio * 100.0
        ));
    f.render_widget(gauge, cols[2]);
}

fn draw_table(f: &mut Frame, area: Rect, app: &mut AppState) {
    let items = app.visible_torrents();
    let header_cells = [
        "ID", "State", "Model", "Progress", "Size", "↓ Down", "↑ Up", "Peers", "ETA",
    ]
    .iter()
    .map(|h| {
        Cell::from(*h).style(
            Style::default()
                .fg(C_BRAND)
                .add_modifier(Modifier::BOLD),
        )
    });
    let header = Row::new(header_cells).height(1);

    let rows: Vec<Row> = items
        .iter()
        .map(|t| {
            let (badge, color) = state_badge(t);
            let ratio = progress_ratio(t);
            let size = if t.stats.total_bytes > 0 {
                format!(
                    "{} / {}",
                    format_bytes(t.stats.progress_bytes),
                    format_bytes(t.stats.total_bytes)
                )
            } else {
                "metadata…".into()
            };
            Row::new(vec![
                Cell::from(format!("{}", t.id)).style(Style::default().fg(C_MUTED)),
                Cell::from(badge).style(Style::default().fg(color).add_modifier(Modifier::BOLD)),
                Cell::from(display_name(t)),
                Cell::from(unicode_bar(ratio, 12)).style(Style::default().fg(color)),
                Cell::from(size),
                Cell::from(format_speed(t.stats.download_bps)).style(Style::default().fg(C_DOWN)),
                Cell::from(format_speed(t.stats.upload_bps)).style(Style::default().fg(C_UP)),
                Cell::from(format!("{}/{}", t.stats.live_peers, t.stats.seen_peers)),
                Cell::from(format_eta(t)).style(Style::default().fg(C_MUTED)),
            ])
        })
        .collect();

    let title = if !app.filter.is_empty() || matches!(app.mode, InputMode::Filter) {
        format!(
            " Torrents [sort: {}] [filter: {}_] ",
            app.sort_by.label(),
            app.filter
        )
    } else {
        format!(" Torrents [sort: {}] ", app.sort_by.label())
    };

    let widths = [
        Constraint::Length(4),
        Constraint::Length(6),
        Constraint::Min(24),
        Constraint::Length(20),
        Constraint::Length(21),
        Constraint::Length(12),
        Constraint::Length(12),
        Constraint::Length(8),
        Constraint::Length(8),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(C_MUTED))
                .title(title),
        )
        .row_highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");

    f.render_stateful_widget(table, area, &mut app.table_state);
}

fn draw_inspector(f: &mut Frame, area: Rect, app: &AppState) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(C_MUTED))
        .title(" Model Inspector ");

    let lines = if let Some(t) = app.selected_torrent() {
        let (badge, color) = state_badge(t);
        let share_ratio = if t.stats.progress_bytes > 0 {
            t.stats.uploaded_bytes as f64 / t.stats.progress_bytes as f64
        } else {
            0.0
        };
        let mut out = vec![
            Line::from(vec![
                Span::styled("Name: ", Style::default().fg(C_MUTED)),
                Span::styled(
                    display_name(t),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw("   "),
                Span::styled(
                    format!("[{badge}]"),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::raw("   "),
                Span::styled("Infohash: ", Style::default().fg(C_MUTED)),
                Span::raw(t.infohash.clone()),
            ]),
            Line::from(vec![
                Span::styled("Path: ", Style::default().fg(C_MUTED)),
                Span::raw(t.output_folder.display().to_string()),
            ]),
            Line::from(vec![
                Span::styled("Data: ", Style::default().fg(C_MUTED)),
                Span::raw(format!(
                    "{} / {} ({:.1}%)",
                    format_bytes(t.stats.progress_bytes),
                    format_bytes(t.stats.total_bytes),
                    progress_ratio(t) * 100.0
                )),
                Span::raw("   "),
                Span::styled("Uploaded: ", Style::default().fg(C_MUTED)),
                Span::styled(
                    format!("{} (ratio {:.2})", format_bytes(t.stats.uploaded_bytes), share_ratio),
                    Style::default().fg(C_UP),
                ),
                Span::raw("   "),
                Span::styled("Peers: ", Style::default().fg(C_MUTED)),
                Span::raw(format!("{} live / {} seen", t.stats.live_peers, t.stats.seen_peers)),
                Span::raw("   "),
                Span::styled("ETA: ", Style::default().fg(C_MUTED)),
                Span::raw(format_eta(t)),
            ]),
            Line::from(vec![
                Span::styled("Magnet: ", Style::default().fg(C_MUTED)),
                Span::styled(t.magnet_uri.clone(), Style::default().fg(C_MUTED)),
            ]),
        ];
        if let Some(err) = &t.stats.error {
            out.push(Line::from(vec![
                Span::styled("Error: ", Style::default().fg(C_ERR).add_modifier(Modifier::BOLD)),
                Span::styled(err.clone(), Style::default().fg(C_ERR)),
            ]));
        } else if t.stats.finished {
            out.push(Line::from(vec![
                Span::styled("Ready: ", Style::default().fg(C_LIVE).add_modifier(Modifier::BOLD)),
                Span::raw(format!(
                    "modeltorrent verify \"{}\"",
                    t.output_folder.display()
                )),
            ]));
        }
        out
    } else if let Some(err) = &app.last_error {
        vec![
            Line::from(Span::styled(
                format!("Waiting for daemon at {}…", app.daemon_url),
                Style::default().fg(C_WARN),
            )),
            Line::from(Span::styled(err.clone(), Style::default().fg(C_MUTED))),
        ]
    } else {
        vec![Line::from(Span::styled(
            "No OpenWeight torrents active. Press [a] to add a magnet or .torrent, or [r] to rescan models_dir.",
            Style::default().fg(C_MUTED),
        ))]
    };

    f.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: true }), area);
}

fn draw_footer(f: &mut Frame, area: Rect, app: &AppState) {
    let line = if let Some(t) = &app.toast {
        Line::from(Span::styled(
            format!(" {} ", t.message),
            Style::default()
                .fg(if t.is_error { C_ERR } else { C_LIVE })
                .add_modifier(Modifier::BOLD),
        ))
    } else if matches!(app.mode, InputMode::Filter) {
        Line::from(vec![
            Span::styled(" FILTER ", Style::default().fg(Color::Black).bg(C_BRAND)),
            Span::raw(format!(" {}_  ", app.filter)),
            Span::styled("(Enter: apply · Esc: clear)", Style::default().fg(C_MUTED)),
        ])
    } else {
        Line::from(vec![
            Span::styled(" ↑↓/jk", Style::default().fg(C_BRAND)),
            Span::raw(" move  "),
            Span::styled("Space/p", Style::default().fg(C_BRAND)),
            Span::raw(" pause/resume  "),
            Span::styled("a", Style::default().fg(C_BRAND)),
            Span::raw(" add  "),
            Span::styled("r", Style::default().fg(C_BRAND)),
            Span::raw(" rescan  "),
            Span::styled("/", Style::default().fg(C_BRAND)),
            Span::raw(" filter  "),
            Span::styled("s", Style::default().fg(C_BRAND)),
            Span::raw(" sort  "),
            Span::styled("?", Style::default().fg(C_BRAND)),
            Span::raw(" help  "),
            Span::styled("q", Style::default().fg(C_BRAND)),
            Span::raw(" quit"),
        ])
    };
    f.render_widget(Paragraph::new(line), area);
}

fn draw_add_modal(f: &mut Frame, input: &str, overwrite: bool) {
    let area = centered_rect(76, 30, f.area());
    f.render_widget(Clear, area);
    let ow_label = if overwrite { "[x] overwrite / resume existing dir" } else { "[ ] overwrite / resume existing dir" };
    let text = vec![
        Line::from("Paste an OpenWeight magnet URI, .torrent path/URL, or Hub model ID:"),
        Line::from(""),
        Line::from(Span::styled(
            format!("> {input}_"),
            Style::default().fg(C_BRAND).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(ow_label, Style::default().fg(C_WARN))),
        Line::from(""),
        Line::from(Span::styled(
            "Enter: queue torrent   Tab: toggle overwrite   Esc: cancel",
            Style::default().fg(C_MUTED),
        )),
    ];
    let modal = Paragraph::new(text)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(C_BRAND))
                .title(" Add OpenWeight Model Torrent "),
        )
        .wrap(Wrap { trim: false });
    f.render_widget(modal, area);
}

fn draw_help_modal(f: &mut Frame) {
    let area = centered_rect(64, 52, f.area());
    f.render_widget(Clear, area);
    let text = vec![
        Line::from(Span::styled(
            "ModelTorrent Persistent TUI — Keybindings",
            Style::default().fg(C_BRAND).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from("  ↑ / ↓ or j / k   Move selection"),
        Line::from("  g / G            Jump to top / bottom"),
        Line::from("  Space or p       Pause / resume selected torrent"),
        Line::from("  a                Add magnet URI, .torrent, or Hub ID"),
        Line::from("  r                Rescan models_dir for new OpenWeight models"),
        Line::from("  / or f           Filter torrents by name, state, or infohash"),
        Line::from("  s                Cycle sort column (ID, Down, Up, Progress, Peers, Name)"),
        Line::from("  ?                Toggle this help screen"),
        Line::from("  q or Ctrl-C      Quit (daemon keeps running in background)"),
        Line::from(""),
        Line::from(Span::styled(
            "Tip: monitor a remote daemon over SSH tunnel:",
            Style::default().fg(C_MUTED),
        )),
        Line::from(Span::styled(
            "  ssh -L 7878:127.0.0.1:7878 agent@studio -N & modeltorrent tui",
            Style::default().fg(C_LIVE),
        )),
    ];
    let modal = Paragraph::new(text)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(C_BRAND))
                .title(" Help (Esc to close) "),
        )
        .wrap(Wrap { trim: false });
    f.render_widget(modal, area);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::TransferSnapshot;
    use std::path::PathBuf;

    fn sample_torrent(name: &str, folder: &str, magnet: &str) -> DaemonTorrentInfo {
        DaemonTorrentInfo {
            id: 0,
            name: name.into(),
            infohash: "0123456789abcdef0123456789abcdef01234567".into(),
            magnet_uri: magnet.into(),
            output_folder: PathBuf::from(folder),
            stats: TransferSnapshot {
                state: "live".into(),
                progress_bytes: 500,
                total_bytes: 1000,
                uploaded_bytes: 250,
                download_bps: 100,
                upload_bps: 50,
                live_peers: 4,
                seen_peers: 12,
                finished: false,
                error: None,
            },
        }
    }

    #[test]
    fn display_name_prefers_folder_over_raw_magnet() {
        let t = sample_torrent(
            "magnet:?xt=urn:btih:0123456789abcdef&dn=Qwen4-35B",
            "/Volumes/FreePiBackup/ModelTorrent/Qwen4-35B-A3B-FP8",
            "magnet:?xt=urn:btih:0123456789abcdef&dn=Qwen4-35B",
        );
        assert_eq!(display_name(&t), "Qwen4-35B-A3B-FP8");
    }

    #[test]
    fn display_name_falls_back_to_magnet_dn() {
        let t = sample_torrent(
            "magnet:?xt=urn:btih:0123456789abcdef&dn=DeepSeek-V4.1-Flash",
            "",
            "magnet:?xt=urn:btih:0123456789abcdef&dn=DeepSeek-V4.1-Flash",
        );
        assert_eq!(display_name(&t), "DeepSeek-V4.1-Flash");
    }

    #[test]
    fn format_eta_and_bar() {
        let t = sample_torrent("Qwen4", "/tmp/Qwen4", "magnet:?xt=urn:btih:abc");
        assert_eq!(format_eta(&t), "5s");
        let bar = unicode_bar(0.5, 10);
        assert!(bar.contains("█████░░░░░"));
        assert!(bar.contains("50.0%"));
    }
}
