//! Persistent, high-craft terminal UI (`modeltorrent tui` / `modeltorrent top`)
//! for monitoring and controlling OpenWeight AI/ML model torrents on a running daemon.

use std::collections::{HashMap, VecDeque};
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
use ratatui::symbols::{self, Marker};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Axis, Block, BorderType, Borders, Cell, Chart, Clear, Dataset, GraphType, LineGauge, Paragraph,
    Row, Sparkline, Table, TableState, Wrap,
};
use ratatui::{Frame, Terminal};

use crate::daemon::{DaemonAddRequest, DaemonClient, DaemonStatus, DaemonTorrentInfo};
use crate::error::AppError;
use crate::ui::{format_bytes, format_speed};

const MAX_HISTORY: usize = 60;
const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Configuration options for launching the persistent TUI.
#[derive(Debug, Clone)]
pub struct TuiOptions {
    pub daemon_url: String,
    pub refresh_ms: u64,
}

#[derive(Debug, Clone, Copy)]
struct Palette {
    name: &'static str,
    brand: Color,
    live: Color,
    down: Color,
    up: Color,
    warn: Color,
    err: Color,
    accent: Color,
    text: Color,
    muted: Color,
    border: Color,
    border_hi: Color,
    sel_bg: Color,
}

const THEMES: &[Palette] = &[
    Palette {
        name: "Midnight",
        brand: Color::Rgb(56, 189, 248),     // electric sky cyan
        live: Color::Rgb(52, 211, 153),      // neon emerald
        down: Color::Rgb(34, 211, 238),      // bright cyan
        up: Color::Rgb(192, 132, 252),       // orchid violet
        warn: Color::Rgb(251, 191, 36),      // warm amber
        err: Color::Rgb(251, 113, 133),      // coral red
        accent: Color::Rgb(129, 140, 248),   // indigo
        text: Color::Rgb(241, 245, 249),     // ice white
        muted: Color::Rgb(148, 163, 184),    // cool slate
        border: Color::Rgb(51, 65, 85),      // deep slate
        border_hi: Color::Rgb(56, 189, 248), // sky highlight
        sel_bg: Color::Rgb(30, 41, 59),      // deep indigo row bg
    },
    Palette {
        name: "Phosphor",
        brand: Color::Rgb(74, 222, 128),     // phosphor green
        live: Color::Rgb(52, 211, 153),      // emerald
        down: Color::Rgb(134, 239, 172),     // mint
        up: Color::Rgb(250, 204, 21),        // lime-gold
        warn: Color::Rgb(251, 191, 36),      // amber
        err: Color::Rgb(248, 113, 113),      // red
        accent: Color::Rgb(45, 212, 191),    // teal
        text: Color::Rgb(236, 253, 245),     // soft white-green
        muted: Color::Rgb(110, 150, 128),    // muted sage
        border: Color::Rgb(34, 84, 61),      // forest slate
        border_hi: Color::Rgb(74, 222, 128), // phosphor highlight
        sel_bg: Color::Rgb(20, 48, 36),      // deep emerald row bg
    },
    Palette {
        name: "Amber CRT",
        brand: Color::Rgb(251, 191, 36),     // warm amber
        live: Color::Rgb(163, 230, 53),      // chartreuse
        down: Color::Rgb(253, 186, 116),     // tangerine
        up: Color::Rgb(244, 114, 182),       // rose
        warn: Color::Rgb(250, 204, 21),      // gold
        err: Color::Rgb(251, 113, 133),      // coral
        accent: Color::Rgb(251, 146, 60),    // orange
        text: Color::Rgb(254, 243, 199),     // warm ivory
        muted: Color::Rgb(168, 142, 110),    // warm taupe
        border: Color::Rgb(92, 64, 38),      // bronze border
        border_hi: Color::Rgb(251, 191, 36), // amber highlight
        sel_bg: Color::Rgb(56, 38, 22),      // deep espresso row bg
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Id,
    Download,
    Upload,
    Progress,
    Peers,
    Name,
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
    theme_idx: usize,
    tick: usize,
    down_history: VecDeque<u64>,
    up_history: VecDeque<u64>,
    per_torrent_down: HashMap<String, VecDeque<u64>>,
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
            theme_idx: 0,
            tick: 0,
            down_history: VecDeque::from(vec![0; MAX_HISTORY]),
            up_history: VecDeque::from(vec![0; MAX_HISTORY]),
            per_torrent_down: HashMap::new(),
            peak_down_bps: 0,
            peak_up_bps: 0,
            toast: None,
        }
    }

    fn palette(&self) -> Palette {
        THEMES[self.theme_idx % THEMES.len()]
    }

    fn cycle_theme(&mut self) {
        self.theme_idx = (self.theme_idx + 1) % THEMES.len();
        let name = self.palette().name;
        self.set_toast(format!("Theme: {name}"), false);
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
        self.down_history.push_back(total_down);
        if total_down > self.peak_down_bps {
            self.peak_down_bps = total_down;
        }

        if self.up_history.len() >= MAX_HISTORY {
            self.up_history.pop_front();
        }
        self.up_history.push_back(total_up);
        if total_up > self.peak_up_bps {
            self.peak_up_bps = total_up;
        }

        for t in &status.torrents {
            let hist = self
                .per_torrent_down
                .entry(t.infohash.clone())
                .or_insert_with(|| VecDeque::from(vec![0; 40]));
            if hist.len() >= 40 {
                hist.pop_front();
            }
            hist.push_back(t.stats.download_bps / 1024);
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

/// Detect a concise OpenWeight format/quant tag from a model name for visual tagging.
pub fn detect_tag(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    if lower.contains("gguf") {
        Some("GGUF")
    } else if lower.contains("fp8") {
        Some("FP8")
    } else if lower.contains("mlx") || lower.contains("oq4") {
        Some("MLX")
    } else if lower.contains("lora") || lower.contains("turbo") {
        Some("LoRA")
    } else if lower.contains("comfy") || lower.contains("fl2va") {
        Some("Comfy")
    } else if lower.contains("iq8") || lower.contains("q4") || lower.contains("q8") {
        Some("Quant")
    } else if lower.contains("onnx") {
        Some("ONNX")
    } else {
        None
    }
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

/// Smooth 8x sub-character Unicode progress bar (`█▉▊▋▌▍▎▏`).
fn smooth_bar(ratio: f64, width: usize) -> String {
    const BLOCKS: &[char] = &[' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'];
    let clamped = ratio.clamp(0.0, 1.0);
    let total_eighths = (clamped * (width * 8) as f64).round() as usize;
    let full = total_eighths / 8;
    let rem = total_eighths % 8;

    let mut s = String::with_capacity(width * 3 + 8);
    for _ in 0..full.min(width) {
        s.push('█');
    }
    if full < width {
        if rem > 0 {
            s.push(BLOCKS[rem]);
            for _ in (full + 1)..width {
                s.push('░');
            }
        } else {
            for _ in full..width {
                s.push('░');
            }
        }
    }
    format!("{s} {:5.1}%", clamped * 100.0)
}

fn state_badge(t: &DaemonTorrentInfo, p: Palette) -> (&'static str, Color) {
    if t.stats.error.is_some() {
        return ("✖ ERR ", p.err);
    }
    match t.stats.state.as_str() {
        "paused" => ("❚ PAUS", p.warn),
        "initializing" => ("◌ INIT", p.accent),
        "live" if t.stats.finished => ("● SEED", p.live),
        "live" if t.stats.download_bps > 0 => ("▼ DOWN", p.down),
        "live" => ("◈ SYNC", p.accent),
        _ => ("· WAIT", p.muted),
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
    let mut last_anim = Instant::now();

    loop {
        app.clear_expired_toast();

        if last_anim.elapsed() >= Duration::from_millis(140) {
            app.tick = app.tick.wrapping_add(1);
            last_anim = Instant::now();
        }

        if last_poll.elapsed() >= refresh_interval {
            match client.status().await {
                Ok(status) => app.update_status(status),
                Err(e) => app.record_disconnect(e.to_string()),
            }
            last_poll = Instant::now();
        }

        guard.terminal.draw(|f| draw_ui(f, &mut app))?;

        let poll_wait = Duration::from_millis(70);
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
                        KeyCode::Char('t') => app.cycle_theme(),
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
                                    client.resume(sel.id, Some(&sel.infohash)).await
                                } else {
                                    client.pause(sel.id, Some(&sel.infohash)).await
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

fn rounded_block<'a>(title: impl Into<Line<'a>>, border_color: Color) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .title(title)
}

fn draw_ui(f: &mut Frame, app: &mut AppState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(4), // Hero KPI cards
            Constraint::Length(8), // Braille throughput chart + swarm progress
            Constraint::Min(8),    // Torrents table
            Constraint::Length(8), // Selected model inspector + live activity
            Constraint::Length(1), // Footer keybinds / toast
        ])
        .split(f.area());

    draw_kpi_header(f, chunks[0], app);
    draw_charts(f, chunks[1], app);
    draw_table(f, chunks[2], app);
    draw_inspector(f, chunks[3], app);
    draw_footer(f, chunks[4], app);

    match &app.mode {
        InputMode::AddTorrent { input, overwrite } => {
            draw_add_modal(f, input, *overwrite, app.palette());
        }
        InputMode::Help => {
            draw_help_modal(f, app.palette());
        }
        _ => {}
    }
}

fn draw_kpi_header(f: &mut Frame, area: Rect, app: &AppState) {
    let p = app.palette();
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(30),
            Constraint::Percentage(24),
            Constraint::Percentage(20),
            Constraint::Percentage(26),
        ])
        .split(area);

    let (
        uptime,
        port,
        dir,
        total_cnt,
        seeding_cnt,
        down_bps,
        up_bps,
        live_peers,
        seen_peers,
        done_b,
        total_b,
        up_b,
    ) = if let Some(s) = &app.status {
        (
            format_duration(s.uptime_secs),
            s.bt_listen_port
                .map(|pt| format!(":{pt}"))
                .unwrap_or_else(|| "—".into()),
            s.models_dir.display().to_string(),
            s.torrents.len(),
            s.torrents.iter().filter(|t| t.stats.finished).count(),
            s.torrents.iter().map(|t| t.stats.download_bps).sum::<u64>(),
            s.torrents.iter().map(|t| t.stats.upload_bps).sum::<u64>(),
            s.torrents.iter().map(|t| t.stats.live_peers).sum::<u32>(),
            s.torrents.iter().map(|t| t.stats.seen_peers).sum::<u32>(),
            s.torrents.iter().map(|t| t.stats.progress_bytes).sum::<u64>(),
            s.torrents.iter().map(|t| t.stats.total_bytes).sum::<u64>(),
            s.torrents.iter().map(|t| t.stats.uploaded_bytes).sum::<u64>(),
        )
    } else {
        (
            "—".into(),
            "—".into(),
            app.daemon_url.clone(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        )
    };

    let active_transfer = down_bps > 0 || up_bps > 0;
    let pulse = if !app.connected {
        "◎"
    } else if active_transfer {
        SPINNER_FRAMES[app.tick % SPINNER_FRAMES.len()]
    } else {
        "◉"
    };

    // Card 1: Brand & Daemon
    let c1 = vec![
        Line::from(vec![
            Span::styled(
                format!(" {pulse} "),
                Style::default()
                    .fg(if app.connected { p.live } else { p.warn })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if app.connected { "LIVE" } else { "RECONNECTING" },
                Style::default()
                    .fg(if app.connected { p.live } else { p.warn })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  up {uptime}  bt{port}"), Style::default().fg(p.muted)),
        ]),
        Line::from(vec![Span::styled(
            format!(" {dir}"),
            Style::default().fg(p.muted),
        )]),
    ];
    let title1 = Line::from(vec![
        Span::styled(" ◆ ModelTorrent ", Style::default().fg(p.brand).add_modifier(Modifier::BOLD)),
        Span::styled(format!("[{}] ", p.name), Style::default().fg(p.muted)),
    ]);
    f.render_widget(
        Paragraph::new(c1).block(rounded_block(
            title1,
            if app.connected { p.border_hi } else { p.warn },
        )),
        cols[0],
    );

    // Card 2: Throughput
    let c2 = vec![
        Line::from(vec![
            Span::styled(
                format!(" ▼ {:>11}", format_speed(down_bps)),
                Style::default().fg(p.down).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  pk {}", format_speed(app.peak_down_bps)),
                Style::default().fg(p.muted),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                format!(" ▲ {:>11}", format_speed(up_bps)),
                Style::default().fg(p.up).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  pk {}", format_speed(app.peak_up_bps)),
                Style::default().fg(p.muted),
            ),
        ]),
    ];
    f.render_widget(
        Paragraph::new(c2).block(rounded_block(
            Span::styled(" Throughput ", Style::default().fg(p.down)),
            p.border,
        )),
        cols[1],
    );

    // Card 3: Swarm Peers
    let active_dl = total_cnt.saturating_sub(seeding_cnt);
    let c3 = vec![
        Line::from(vec![
            Span::styled(
                format!(" {live_peers}"),
                Style::default().fg(p.text).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" live / {seen_peers} seen"), Style::default().fg(p.muted)),
        ]),
        Line::from(vec![
            Span::styled(format!(" {total_cnt} models "), Style::default().fg(p.text)),
            Span::styled(format!("({seeding_cnt} seed · {active_dl} dl)"), Style::default().fg(p.muted)),
        ]),
    ];
    f.render_widget(
        Paragraph::new(c3).block(rounded_block(
            Span::styled(" OpenWeight Swarm ", Style::default().fg(p.accent)),
            p.border,
        )),
        cols[2],
    );

    // Card 4: Data Volume
    let ratio = if done_b > 0 {
        up_b as f64 / done_b as f64
    } else {
        0.0
    };
    let c4 = vec![
        Line::from(vec![
            Span::styled(
                format!(" {}", format_bytes(done_b)),
                Style::default().fg(p.live).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" / {}", format_bytes(total_b)), Style::default().fg(p.muted)),
        ]),
        Line::from(vec![
            Span::styled(format!(" ↑ {}", format_bytes(up_b)), Style::default().fg(p.up)),
            Span::styled(format!("  ratio {ratio:.2}"), Style::default().fg(p.muted)),
        ]),
    ];
    f.render_widget(
        Paragraph::new(c4).block(rounded_block(
            Span::styled(" Storage & Ratio ", Style::default().fg(p.live)),
            p.border,
        )),
        cols[3],
    );
}

fn draw_charts(f: &mut Frame, area: Rect, app: &AppState) {
    let p = app.palette();
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(68), Constraint::Percentage(32)])
        .split(area);

    // High-resolution Braille dual-line throughput chart (KB/s -> MB/s auto-scaled)
    let max_bps = app
        .down_history
        .iter()
        .chain(app.up_history.iter())
        .copied()
        .max()
        .unwrap_or(0)
        .max(1024 * 100); // floor at 100 KB/s so chart stays calm when idle
    let y_max = (max_bps as f64 / 1_048_576.0).max(0.5);

    let down_pts: Vec<(f64, f64)> = app
        .down_history
        .iter()
        .enumerate()
        .map(|(i, &bps)| (i as f64, bps as f64 / 1_048_576.0))
        .collect();
    let up_pts: Vec<(f64, f64)> = app
        .up_history
        .iter()
        .enumerate()
        .map(|(i, &bps)| (i as f64, bps as f64 / 1_048_576.0))
        .collect();

    let datasets = vec![
        Dataset::default()
            .name("↓ Down")
            .marker(Marker::Braille)
            .graph_type(GraphType::Line)
            .style(Style::default().fg(p.down))
            .data(&down_pts),
        Dataset::default()
            .name("↑ Up")
            .marker(Marker::Braille)
            .graph_type(GraphType::Line)
            .style(Style::default().fg(p.up))
            .data(&up_pts),
    ];

    let y_mid = y_max / 2.0;
    let chart = Chart::new(datasets)
        .block(rounded_block(
            Line::from(vec![
                Span::styled(" Live Bandwidth ", Style::default().fg(p.brand).add_modifier(Modifier::BOLD)),
                Span::styled("(Braille · 60s) ", Style::default().fg(p.muted)),
            ]),
            p.border,
        ))
        .x_axis(
            Axis::default()
                .style(Style::default().fg(p.muted))
                .bounds([0.0, (MAX_HISTORY - 1) as f64]),
        )
        .y_axis(
            Axis::default()
                .style(Style::default().fg(p.muted))
                .bounds([0.0, y_max * 1.1])
                .labels(vec![
                    Span::raw("0"),
                    Span::raw(format!("{y_mid:.1}M")),
                    Span::raw(format!("{y_max:.1}M")),
                ]),
        );
    f.render_widget(chart, cols[0]);

    // Right panel: Overall Swarm Gauge + Top Active Transfers
    let right_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(3)])
        .split(cols[1]);

    let (done_b, total_b) = if let Some(s) = &app.status {
        (
            s.torrents.iter().map(|t| t.stats.progress_bytes).sum::<u64>(),
            s.torrents.iter().map(|t| t.stats.total_bytes).sum::<u64>(),
        )
    } else {
        (0, 0)
    };
    let ratio = if total_b > 0 {
        (done_b as f64 / total_b as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let line_gauge = LineGauge::default()
        .block(rounded_block(
            Span::styled(" Aggregate Progress ", Style::default().fg(p.live)),
            p.border,
        ))
        .filled_style(Style::default().fg(p.live).add_modifier(Modifier::BOLD))
        .unfilled_style(Style::default().fg(p.border))
        .line_set(symbols::line::THICK)
        .ratio(ratio)
        .label(format!("{:.1}%", ratio * 100.0));
    f.render_widget(line_gauge, right_chunks[0]);

    // Top 3 active movers
    let mut movers: Vec<&DaemonTorrentInfo> = app
        .status
        .as_ref()
        .map(|s| s.torrents.iter().collect())
        .unwrap_or_default();
    movers.sort_by(|a, b| {
        (b.stats.download_bps + b.stats.upload_bps)
            .cmp(&(a.stats.download_bps + a.stats.upload_bps))
            .then_with(|| b.stats.live_peers.cmp(&a.stats.live_peers))
    });
    let mover_lines: Vec<Line> = if movers.is_empty() {
        vec![Line::from(Span::styled(" No active transfers", Style::default().fg(p.muted)))]
    } else {
        movers
            .into_iter()
            .take(3)
            .map(|t| {
                let name = display_name(t);
                let short = if name.len() > 22 {
                    format!("{}…", &name[..21])
                } else {
                    name
                };
                Line::from(vec![
                    Span::styled(format!(" {short:<22} "), Style::default().fg(p.text)),
                    Span::styled(
                        format!("↓{}", format_speed(t.stats.download_bps)),
                        Style::default().fg(p.down),
                    ),
                ])
            })
            .collect()
    };
    f.render_widget(
        Paragraph::new(mover_lines).block(rounded_block(
            Span::styled(" Top Movers ", Style::default().fg(p.accent)),
            p.border,
        )),
        right_chunks[1],
    );
}

fn draw_table(f: &mut Frame, area: Rect, app: &mut AppState) {
    let p = app.palette();
    let items = app.visible_torrents();
    let header_cells = [
        "ID", "State", "Model", "Tag", "Progress", "Size", "↓ Down", "↑ Up", "Peers", "ETA",
    ]
    .iter()
    .map(|h| {
        Cell::from(*h).style(
            Style::default()
                .fg(p.brand)
                .add_modifier(Modifier::BOLD),
        )
    });
    let header = Row::new(header_cells).height(1);

    let rows: Vec<Row> = items
        .iter()
        .map(|t| {
            let (badge, color) = state_badge(t, p);
            let ratio = progress_ratio(t);
            let name = display_name(t);
            let tag = detect_tag(&name).unwrap_or("—");
            let tag_color = match tag {
                "GGUF" => p.brand,
                "FP8" => p.accent,
                "MLX" => p.live,
                "LoRA" | "Comfy" => p.up,
                "Quant" => p.warn,
                _ => p.muted,
            };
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
                Cell::from(format!("{:>2}", t.id)).style(Style::default().fg(p.muted)),
                Cell::from(badge).style(Style::default().fg(color).add_modifier(Modifier::BOLD)),
                Cell::from(name).style(Style::default().fg(p.text)),
                Cell::from(tag).style(Style::default().fg(tag_color)),
                Cell::from(smooth_bar(ratio, 14)).style(Style::default().fg(color)),
                Cell::from(size).style(Style::default().fg(p.muted)),
                Cell::from(format_speed(t.stats.download_bps)).style(Style::default().fg(
                    if t.stats.download_bps > 0 { p.down } else { p.muted },
                )),
                Cell::from(format_speed(t.stats.upload_bps)).style(Style::default().fg(
                    if t.stats.upload_bps > 0 { p.up } else { p.muted },
                )),
                Cell::from(format!("{}/{}", t.stats.live_peers, t.stats.seen_peers))
                    .style(Style::default().fg(p.text)),
                Cell::from(format_eta(t)).style(Style::default().fg(p.muted)),
            ])
        })
        .collect();

    let title = if !app.filter.is_empty() || matches!(app.mode, InputMode::Filter) {
        Line::from(vec![
            Span::styled(" Torrents ", Style::default().fg(p.brand).add_modifier(Modifier::BOLD)),
            Span::styled(format!("sort:{} ", app.sort_by.label()), Style::default().fg(p.muted)),
            Span::styled(
                format!("filter:{}_ ", app.filter),
                Style::default().fg(p.warn).add_modifier(Modifier::BOLD),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(" Torrents ", Style::default().fg(p.brand).add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("({} shown · sort: {}) ", items.len(), app.sort_by.label()),
                Style::default().fg(p.muted),
            ),
        ])
    };

    let widths = [
        Constraint::Length(3),
        Constraint::Length(7),
        Constraint::Min(22),
        Constraint::Length(6),
        Constraint::Length(22),
        Constraint::Length(20),
        Constraint::Length(11),
        Constraint::Length(11),
        Constraint::Length(9),
        Constraint::Length(8),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .block(rounded_block(title, p.border))
        .row_highlight_style(
            Style::default()
                .bg(p.sel_bg)
                .fg(p.text)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");

    f.render_stateful_widget(table, area, &mut app.table_state);
}

fn draw_inspector(f: &mut Frame, area: Rect, app: &AppState) {
    let p = app.palette();
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(64), Constraint::Percentage(36)])
        .split(area);

    let left_block = rounded_block(
        Span::styled(" Model Inspector ", Style::default().fg(p.brand).add_modifier(Modifier::BOLD)),
        p.border,
    );

    if let Some(t) = app.selected_torrent() {
        let (badge, color) = state_badge(t, p);
        let name = display_name(t);
        let share_ratio = if t.stats.progress_bytes > 0 {
            t.stats.uploaded_bytes as f64 / t.stats.progress_bytes as f64
        } else {
            0.0
        };
        let mut out = vec![
            Line::from(vec![
                Span::styled(" Model   ", Style::default().fg(p.muted)),
                Span::styled(name.clone(), Style::default().fg(p.text).add_modifier(Modifier::BOLD)),
                Span::raw("  "),
                Span::styled(format!("[{badge}]"), Style::default().fg(color).add_modifier(Modifier::BOLD)),
                if let Some(tag) = detect_tag(&name) {
                    Span::styled(format!("  <{tag}>"), Style::default().fg(p.accent))
                } else {
                    Span::raw("")
                },
            ]),
            Line::from(vec![
                Span::styled(" Hash    ", Style::default().fg(p.muted)),
                Span::styled(t.infohash.clone(), Style::default().fg(p.text)),
            ]),
            Line::from(vec![
                Span::styled(" Folder  ", Style::default().fg(p.muted)),
                Span::styled(t.output_folder.display().to_string(), Style::default().fg(p.text)),
            ]),
            Line::from(vec![
                Span::styled(" Data    ", Style::default().fg(p.muted)),
                Span::styled(
                    format!(
                        "{} / {} ({:.1}%)",
                        format_bytes(t.stats.progress_bytes),
                        format_bytes(t.stats.total_bytes),
                        progress_ratio(t) * 100.0
                    ),
                    Style::default().fg(p.text),
                ),
                Span::styled("   ↑ ", Style::default().fg(p.up)),
                Span::styled(
                    format!("{} (ratio {:.2})", format_bytes(t.stats.uploaded_bytes), share_ratio),
                    Style::default().fg(p.up),
                ),
                Span::styled("   ETA ", Style::default().fg(p.muted)),
                Span::styled(format_eta(t), Style::default().fg(p.text)),
            ]),
        ];
        if let Some(err) = &t.stats.error {
            out.push(Line::from(vec![
                Span::styled(" Error   ", Style::default().fg(p.err).add_modifier(Modifier::BOLD)),
                Span::styled(err.clone(), Style::default().fg(p.err)),
            ]));
        } else if t.stats.finished {
            out.push(Line::from(vec![
                Span::styled(" Verify  ", Style::default().fg(p.live).add_modifier(Modifier::BOLD)),
                Span::styled(
                    format!("modeltorrent verify \"{}\"", t.output_folder.display()),
                    Style::default().fg(p.live),
                ),
            ]));
        } else {
            out.push(Line::from(vec![
                Span::styled(" Peers   ", Style::default().fg(p.muted)),
                Span::styled(
                    format!("{} live / {} seen in swarm", t.stats.live_peers, t.stats.seen_peers),
                    Style::default().fg(p.text),
                ),
            ]));
        }
        f.render_widget(Paragraph::new(out).block(left_block).wrap(Wrap { trim: true }), cols[0]);

        // Right panel: per-model sparkline + progress gauge
        let right_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(4), Constraint::Length(3)])
            .split(cols[1]);

        let hist: Vec<u64> = app
            .per_torrent_down
            .get(&t.infohash)
            .map(|d| d.iter().copied().collect())
            .unwrap_or_else(|| vec![0; 40]);
        let spark = Sparkline::default()
            .block(rounded_block(
                Span::styled(
                    format!(" Selected ↓ {} ", format_speed(t.stats.download_bps)),
                    Style::default().fg(p.down),
                ),
                p.border,
            ))
            .data(&hist)
            .style(Style::default().fg(p.down));
        f.render_widget(spark, right_chunks[0]);

        let sel_ratio = progress_ratio(t);
        let sel_gauge = LineGauge::default()
            .block(rounded_block(
                Span::styled(" Completion ", Style::default().fg(color)),
                p.border,
            ))
            .filled_style(Style::default().fg(color).add_modifier(Modifier::BOLD))
            .unfilled_style(Style::default().fg(p.border))
            .line_set(symbols::line::THICK)
            .ratio(sel_ratio)
            .label(format!("{:.1}%", sel_ratio * 100.0));
        f.render_widget(sel_gauge, right_chunks[1]);
    } else {
        let msg = if let Some(err) = &app.last_error {
            vec![
                Line::from(Span::styled(
                    format!(" Waiting for daemon at {}…", app.daemon_url),
                    Style::default().fg(p.warn),
                )),
                Line::from(Span::styled(format!(" {err}"), Style::default().fg(p.muted))),
            ]
        } else {
            vec![Line::from(Span::styled(
                " No OpenWeight torrents active. Press [a] to add a magnet/.torrent or [r] to rescan.",
                Style::default().fg(p.muted),
            ))]
        };
        f.render_widget(Paragraph::new(msg).block(left_block).wrap(Wrap { trim: true }), cols[0]);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(" —", Style::default().fg(p.muted))))
                .block(rounded_block(Span::styled(" Selected Activity ", Style::default().fg(p.muted)), p.border)),
            cols[1],
        );
    }
}

fn draw_footer(f: &mut Frame, area: Rect, app: &AppState) {
    let p = app.palette();
    let key = |k: &'static str, label: &'static str| {
        vec![
            Span::styled(
                format!(" {k} "),
                Style::default().fg(Color::Black).bg(p.brand).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {label} "), Style::default().fg(p.muted)),
        ]
    };

    let line = if let Some(t) = &app.toast {
        Line::from(Span::styled(
            format!(" {} ", t.message),
            Style::default()
                .fg(if t.is_error { p.err } else { p.live })
                .add_modifier(Modifier::BOLD),
        ))
    } else if matches!(app.mode, InputMode::Filter) {
        Line::from(vec![
            Span::styled(
                " FILTER ",
                Style::default().fg(Color::Black).bg(p.warn).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {}_  ", app.filter), Style::default().fg(p.text)),
            Span::styled("(Enter: apply · Esc: clear)", Style::default().fg(p.muted)),
        ])
    } else {
        let mut spans = Vec::new();
        spans.extend(key("↑↓", "move"));
        spans.extend(key("Space", "pause"));
        spans.extend(key("a", "add"));
        spans.extend(key("r", "rescan"));
        spans.extend(key("/", "filter"));
        spans.extend(key("s", "sort"));
        spans.extend(key("t", "theme"));
        spans.extend(key("?", "help"));
        spans.extend(key("q", "quit"));
        Line::from(spans)
    };
    f.render_widget(Paragraph::new(line), area);
}

fn draw_add_modal(f: &mut Frame, input: &str, overwrite: bool, p: Palette) {
    let area = centered_rect(76, 32, f.area());
    f.render_widget(Clear, area);
    let ow_label = if overwrite {
        "[✓] overwrite / resume existing model folder"
    } else {
        "[ ] overwrite / resume existing model folder"
    };
    let text = vec![
        Line::from(Span::styled(
            "Paste an OpenWeight magnet URI, .torrent path/URL, or Hub model ID:",
            Style::default().fg(p.text),
        )),
        Line::from(""),
        Line::from(Span::styled(
            format!("▸ {input}_"),
            Style::default().fg(p.brand).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(ow_label, Style::default().fg(p.warn))),
        Line::from(""),
        Line::from(Span::styled(
            "Enter: queue torrent   Tab: toggle overwrite   Esc: cancel",
            Style::default().fg(p.muted),
        )),
    ];
    let modal = Paragraph::new(text)
        .block(rounded_block(
            Span::styled(
                " Add OpenWeight Model Torrent ",
                Style::default().fg(p.brand).add_modifier(Modifier::BOLD),
            ),
            p.border_hi,
        ))
        .wrap(Wrap { trim: false });
    f.render_widget(modal, area);
}

fn draw_help_modal(f: &mut Frame, p: Palette) {
    let area = centered_rect(66, 56, f.area());
    f.render_widget(Clear, area);
    let text = vec![
        Line::from(Span::styled(
            "ModelTorrent Persistent TUI — Keybindings",
            Style::default().fg(p.brand).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from("  ↑ / ↓ or j / k   Move selection"),
        Line::from("  g / G            Jump to top / bottom"),
        Line::from("  Space or p       Pause / resume selected torrent"),
        Line::from("  a                Add magnet URI, .torrent, or Hub ID"),
        Line::from("  r                Rescan models_dir for new OpenWeight models"),
        Line::from("  / or f           Filter torrents by name, state, or infohash"),
        Line::from("  s                Cycle sort column (ID, Down, Up, Progress, Peers, Name)"),
        Line::from("  t                Cycle 24-bit color theme (Midnight, Phosphor, Amber CRT)"),
        Line::from("  ?                Toggle this help screen"),
        Line::from("  q or Ctrl-C      Quit (daemon keeps running in background)"),
        Line::from(""),
        Line::from(Span::styled(
            "Remote Mac Studio tunnel:",
            Style::default().fg(p.muted),
        )),
        Line::from(Span::styled(
            "  ssh -f -N -L 7878:127.0.0.1:7878 agent@100.71.40.63 && modeltorrent tui",
            Style::default().fg(p.live),
        )),
        Line::from(Span::styled(
            "  (set MODELTORRENT_DAEMON_TOKEN to the remote node's daemon.token first)",
            Style::default().fg(p.muted),
        )),
    ];
    let modal = Paragraph::new(text)
        .block(rounded_block(
            Span::styled(" Help (Esc to close) ", Style::default().fg(p.brand)),
            p.border_hi,
        ))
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
        assert_eq!(detect_tag("Qwen4-35B-A3B-FP8"), Some("FP8"));
        assert_eq!(detect_tag("Qwen4-35B-A3B-GGUF"), Some("GGUF"));
        assert_eq!(detect_tag("Qwen4-35B-A3B-oQ4e-mtp"), Some("MLX"));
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
    fn format_eta_and_smooth_bar() {
        let t = sample_torrent("Qwen4", "/tmp/Qwen4", "magnet:?xt=urn:btih:abc");
        assert_eq!(format_eta(&t), "5s");
        let bar = smooth_bar(0.5, 10);
        assert!(bar.contains("█████░░░░░"));
        assert!(bar.contains("50.0%"));
    }
}
