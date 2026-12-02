//! Full-screen interactive Butter (`#FFEFB3`) & Deep Forest Green (`#013E37`) TUI.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use anyhow::Result;
use cremlyn_core::{
    AutoSnapshotOutcome, DEFAULT_RETENTION_DAYS, HistoryStore, LiveCollector, ProcessDetail,
    ProcessInfo, SystemStatus, default_db_path, inspect_process, terminate_process,
};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::canvas::{Canvas, Line as CanvasLine, Points};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap,
};

use crate::ui::{format_bytes, format_uptime};

// Signature Cremlyn palette anchored on Butter (#FFEFB3) and Deep Forest Green (#013E37).
const CANVAS: Color = Color::Rgb(4, 24, 21);
const FOREST: Color = Color::Rgb(1, 62, 55);
const BORDER: Color = Color::Rgb(34, 122, 108);
const BUTTER: Color = Color::Rgb(255, 239, 179);
const SAGE: Color = Color::Rgb(134, 176, 166);
const MINT: Color = Color::Rgb(92, 201, 154);
const AMBER: Color = Color::Rgb(242, 193, 102);
const CORAL: Color = Color::Rgb(232, 116, 97);

const HISTORY_CAP: usize = 90;
const TUI_PROCESS_LIMIT: usize = 80;
const SLOW_REFRESH_EVERY_TICKS: u64 = 4;
const TOAST_DURATION: Duration = Duration::from_secs(4);
const SPEED_PRESETS_MS: &[u64] = &[500, 1_000, 2_000, 5_000];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortMode {
    Memory,
    Cpu,
}

#[derive(Debug, Clone)]
enum Overlay {
    None,
    Inspect(ProcessDetail),
    ConfirmKill { pid: u32, name: String },
}

struct Toast {
    message: String,
    is_error: bool,
    shown_at: Instant,
}

struct App {
    status: SystemStatus,
    cpu_history: VecDeque<f64>,
    sort_mode: SortMode,
    filter_query: String,
    filter_active: bool,
    overlay: Overlay,
    toast: Option<Toast>,
    table_state: TableState,
    speed_idx: usize,
    tick_count: u64,
}

impl App {
    fn new(initial: SystemStatus, interval_secs: u64) -> Self {
        let target_ms = interval_secs.saturating_mul(1_000);
        let speed_idx = SPEED_PRESETS_MS
            .iter()
            .position(|&ms| ms >= target_ms)
            .unwrap_or(SPEED_PRESETS_MS.len() - 1);

        let mut app = Self {
            status: initial,
            cpu_history: VecDeque::with_capacity(HISTORY_CAP),
            sort_mode: SortMode::Memory,
            filter_query: String::new(),
            filter_active: false,
            overlay: Overlay::None,
            toast: None,
            table_state: TableState::default(),
            speed_idx,
            tick_count: 0,
        };
        app.record_history();
        app.clamp_selection();
        app
    }

    fn interval(&self) -> Duration {
        Duration::from_millis(SPEED_PRESETS_MS[self.speed_idx])
    }

    fn update(&mut self, next: SystemStatus) {
        self.status = next;
        self.tick_count = self.tick_count.saturating_add(1);
        self.record_history();
        self.clamp_selection();
        if let Some(ref toast) = self.toast
            && toast.shown_at.elapsed() >= TOAST_DURATION
        {
            self.toast = None;
        }
    }

    fn set_toast(&mut self, message: impl Into<String>, is_error: bool) {
        self.toast = Some(Toast {
            message: message.into(),
            is_error,
            shown_at: Instant::now(),
        });
    }

    fn record_history(&mut self) {
        let cpu = f64::from(self.status.cpu_usage_percent).clamp(0.0, 100.0);
        if self.cpu_history.len() == HISTORY_CAP {
            self.cpu_history.pop_front();
        }
        self.cpu_history.push_back(cpu);
    }

    fn visible_processes(&self) -> Vec<&ProcessInfo> {
        let needle = self.filter_query.trim().to_ascii_lowercase();
        let mut list: Vec<&ProcessInfo> = self
            .status
            .top_memory_processes
            .iter()
            .filter(|p| {
                if needle.is_empty() {
                    true
                } else {
                    p.name.to_ascii_lowercase().contains(&needle)
                        || p.pid.to_string().contains(&needle)
                }
            })
            .collect();

        match self.sort_mode {
            SortMode::Memory => list.sort_by(|a, b| {
                b.memory_bytes
                    .cmp(&a.memory_bytes)
                    .then_with(|| a.pid.cmp(&b.pid))
            }),
            SortMode::Cpu => list.sort_by(|a, b| {
                b.cpu_usage_percent
                    .total_cmp(&a.cpu_usage_percent)
                    .then_with(|| b.memory_bytes.cmp(&a.memory_bytes))
            }),
        }
        list
    }

    fn selected_process(&self) -> Option<ProcessInfo> {
        let idx = self.table_state.selected()?;
        self.visible_processes().get(idx).copied().cloned()
    }

    fn clamp_selection(&mut self) {
        let len = self.visible_processes().len();
        if len == 0 {
            self.table_state.select(None);
        } else {
            let current = self.table_state.selected().unwrap_or(0);
            self.table_state.select(Some(current.min(len - 1)));
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.visible_processes().len();
        if len == 0 {
            self.table_state.select(None);
            return;
        }
        let current = self.table_state.selected().unwrap_or(0) as isize;
        let next = (current + delta).clamp(0, (len - 1) as isize) as usize;
        self.table_state.select(Some(next));
    }

    fn select_first(&mut self) {
        if !self.visible_processes().is_empty() {
            self.table_state.select(Some(0));
        }
    }

    fn select_last(&mut self) {
        let len = self.visible_processes().len();
        if len > 0 {
            self.table_state.select(Some(len - 1));
        }
    }

    fn faster(&mut self) {
        if self.speed_idx > 0 {
            self.speed_idx -= 1;
        }
    }

    fn slower(&mut self) {
        if self.speed_idx + 1 < SPEED_PRESETS_MS.len() {
            self.speed_idx += 1;
        }
    }
}

/// Launch the full-screen interactive Cremlyn observatory TUI.
pub fn run_tui(initial_interval_secs: u64) -> Result<()> {
    let mut collector = LiveCollector::new(TUI_PROCESS_LIMIT);
    // Prime one short interval so the very first frame already has real CPU/process deltas.
    std::thread::sleep(Duration::from_millis(200));
    let initial = collector.sample(true);
    let mut app = App::new(initial, initial_interval_secs);

    // Best-effort local SQLite store for silent 15m baselines and anomaly event captures.
    let store = HistoryStore::open(&default_db_path()).ok();
    record_auto_snapshot_if_due(store.as_ref(), &mut app);

    let mut terminal = ratatui::init();
    let run_result = event_loop(&mut terminal, &mut collector, store.as_ref(), &mut app);
    ratatui::restore();
    run_result
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    collector: &mut LiveCollector,
    store: Option<&HistoryStore>,
    app: &mut App,
) -> Result<()> {
    let mut last_tick = Instant::now();

    loop {
        terminal.draw(|frame| draw_dashboard(frame, app))?;

        let timeout = app.interval().saturating_sub(last_tick.elapsed());
        if event::poll(timeout)?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                break;
            }

            if handle_key(app, collector, key.code, &mut last_tick) {
                break;
            }
        }

        if last_tick.elapsed() >= app.interval() {
            let refresh_slow = (app.tick_count + 1).is_multiple_of(SLOW_REFRESH_EVERY_TICKS);
            let next = collector.sample(refresh_slow);
            app.update(next);
            if refresh_slow {
                record_auto_snapshot_if_due(store, app);
            }
            last_tick = Instant::now();
        }
    }

    Ok(())
}

fn record_auto_snapshot_if_due(store: Option<&HistoryStore>, app: &mut App) {
    let Some(store) = store else {
        return;
    };
    if let Ok(AutoSnapshotOutcome::Event { reason, .. }) =
        store.maybe_record_auto_snapshot(&app.status, DEFAULT_RETENTION_DAYS)
    {
        app.set_toast(format!("● Auto-snapshot saved ({reason})"), false);
    }
}

/// Returns `true` when the application should exit.
fn handle_key(
    app: &mut App,
    collector: &mut LiveCollector,
    code: KeyCode,
    last_tick: &mut Instant,
) -> bool {
    match &app.overlay {
        Overlay::ConfirmKill { pid, name } => {
            let (pid, name) = (*pid, name.clone());
            match code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    app.overlay = Overlay::None;
                    match terminate_process(pid) {
                        Ok(()) => {
                            app.set_toast(format!("✓ Sent SIGTERM to {name} (PID {pid})"), false);
                            let next = collector.sample(true);
                            app.update(next);
                            *last_tick = Instant::now();
                        }
                        Err(err) => {
                            app.set_toast(format!("▲ {err}"), true);
                        }
                    }
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    app.overlay = Overlay::None;
                    app.set_toast("Termination cancelled", false);
                }
                _ => {}
            }
            return false;
        }
        Overlay::Inspect(detail) => {
            let (pid, name) = (detail.pid, detail.name.clone());
            match code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                    app.overlay = Overlay::None;
                }
                KeyCode::Char('x') => {
                    app.overlay = Overlay::ConfirmKill { pid, name };
                }
                _ => {}
            }
            return false;
        }
        Overlay::None => {}
    }

    if app.filter_active {
        match code {
            KeyCode::Esc => {
                app.filter_query.clear();
                app.filter_active = false;
                app.clamp_selection();
            }
            KeyCode::Enter => {
                app.filter_active = false;
            }
            KeyCode::Backspace => {
                app.filter_query.pop();
                app.clamp_selection();
            }
            KeyCode::Char(ch) if !ch.is_control() => {
                app.filter_query.push(ch);
                app.clamp_selection();
            }
            _ => {}
        }
        return false;
    }

    match code {
        KeyCode::Char('q') => return true,
        KeyCode::Esc => {
            if !app.filter_query.is_empty() {
                app.filter_query.clear();
                app.clamp_selection();
            } else {
                return true;
            }
        }
        KeyCode::Char('/') => {
            app.filter_active = true;
        }
        KeyCode::Enter => {
            if let Some(proc_) = app.selected_process() {
                if let Some(detail) = inspect_process(proc_.pid) {
                    app.overlay = Overlay::Inspect(detail);
                } else {
                    app.set_toast(format!("▲ Process {} already exited", proc_.pid), true);
                }
            }
        }
        KeyCode::Char('x') => {
            if let Some(proc_) = app.selected_process() {
                app.overlay = Overlay::ConfirmKill {
                    pid: proc_.pid,
                    name: proc_.name,
                };
            }
        }
        KeyCode::Down | KeyCode::Char('j') => app.move_selection(1),
        KeyCode::Up | KeyCode::Char('k') => app.move_selection(-1),
        KeyCode::PageDown => app.move_selection(10),
        KeyCode::PageUp => app.move_selection(-10),
        KeyCode::Home | KeyCode::Char('g') => app.select_first(),
        KeyCode::End | KeyCode::Char('G') => app.select_last(),
        KeyCode::Char('m') => app.sort_mode = SortMode::Memory,
        KeyCode::Char('c') => app.sort_mode = SortMode::Cpu,
        KeyCode::Char('+') | KeyCode::Char('=') => app.faster(),
        KeyCode::Char('-') | KeyCode::Char('_') => app.slower(),
        KeyCode::Char('r') => {
            let next = collector.sample(true);
            app.update(next);
            *last_tick = Instant::now();
        }
        _ => {}
    }

    false
}

fn draw_dashboard(frame: &mut Frame<'_>, app: &mut App) {
    let area = frame.area();
    frame.render_widget(Block::default().style(Style::default().bg(CANVAS)), area);

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Percentage(34),
            Constraint::Min(10),
            Constraint::Length(1),
        ])
        .split(area);

    draw_top_bar(frame, root[0], app);

    let upper = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(63), Constraint::Percentage(37)])
        .split(root[1]);

    draw_cpu_waveform(frame, upper[0], app);
    draw_cores_and_power(frame, upper[1], app);

    let lower = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
        .split(root[2]);

    let left_stack = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(56), Constraint::Percentage(44)])
        .split(lower[0]);

    draw_memory_and_storage(frame, left_stack[0], app);
    draw_dev_environment(frame, left_stack[1], app);
    draw_processes(frame, lower[1], app);

    draw_footer_bar(frame, root[3], app);

    match &app.overlay {
        Overlay::None => {}
        Overlay::Inspect(detail) => draw_inspect_overlay(frame, area, detail, app),
        Overlay::ConfirmKill { pid, name } => draw_confirm_kill_overlay(frame, area, *pid, name),
    }
}

fn draw_top_bar(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let os_clean = clean_os_name(&app.status.os_version);
    let health = if app.status.failed_user_units.is_empty() {
        Span::styled(
            " ● HEALTHY ",
            Style::default()
                .fg(MINT)
                .bg(FOREST)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            format!(" ▲ {} FAILED ", app.status.failed_user_units.len()),
            Style::default()
                .fg(AMBER)
                .bg(FOREST)
                .add_modifier(Modifier::BOLD),
        )
    };

    let left = Line::from(vec![
        Span::styled(
            " ◆ CREMLYN ",
            Style::default()
                .fg(FOREST)
                .bg(BUTTER)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  {} ", app.status.hostname),
            Style::default()
                .fg(BUTTER)
                .bg(FOREST)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("· {os_clean} · {} ", app.status.kernel_version),
            Style::default().fg(SAGE).bg(FOREST),
        ),
    ]);

    let right = Line::from(vec![
        health,
        Span::styled(
            format!(" · Up {} ", format_uptime(app.status.uptime_secs)),
            Style::default().fg(BUTTER).bg(FOREST),
        ),
        Span::styled(
            format!("· {}ms ", SPEED_PRESETS_MS[app.speed_idx]),
            Style::default().fg(SAGE).bg(FOREST),
        ),
    ]);

    let bg = Block::default().style(Style::default().bg(FOREST));
    frame.render_widget(bg, area);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(20), Constraint::Length(38)])
        .split(area);
    frame.render_widget(Paragraph::new(left), cols[0]);
    frame.render_widget(Paragraph::new(right).alignment(Alignment::Right), cols[1]);
}

fn draw_cpu_waveform(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let cpu = f64::from(app.status.cpu_usage_percent).clamp(0.0, 100.0);
    let temp_span = match app.status.cpu_temp_celsius {
        Some(t) => Span::styled(
            format!(" · {t:.0}°C "),
            Style::default()
                .fg(temp_color(t))
                .add_modifier(Modifier::BOLD),
        ),
        None => Span::raw(" "),
    };

    let title_left = Line::from(vec![
        Span::styled(
            " ▸ CPU WAVEFORM ",
            Style::default().fg(BUTTER).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{cpu:>4.1}%"),
            Style::default()
                .fg(level_color(cpu))
                .add_modifier(Modifier::BOLD),
        ),
        temp_span,
    ]);

    let title_right = Line::from(vec![Span::styled(
        format!(
            " Load {:.2} {:.2} {:.2} ",
            app.status.load_average.one,
            app.status.load_average.five,
            app.status.load_average.fifteen,
        ),
        Style::default().fg(SAGE),
    )]);

    let block = card_block(title_left).title_top(title_right.alignment(Alignment::Right));

    let samples: Vec<f64> = app.cpu_history.iter().copied().collect();
    let max_x = (HISTORY_CAP.saturating_sub(1)) as f64;
    let offset = HISTORY_CAP.saturating_sub(samples.len()) as f64;

    // Mirrored oscilloscope-style Braille waveform in Butter & Mint (inspired by btop's signature look).
    let canvas = Canvas::default()
        .block(block)
        .background_color(CANVAS)
        .marker(Marker::Braille)
        .x_bounds([0.0, max_x])
        .y_bounds([-100.0, 100.0])
        .paint(move |ctx| {
            // Subtle center axis rail
            ctx.draw(&CanvasLine {
                x1: 0.0,
                y1: 0.0,
                x2: max_x,
                y2: 0.0,
                color: FOREST,
            });

            let mut calm_pts = Vec::new();
            let mut warm_pts = Vec::new();
            let mut hot_pts = Vec::new();

            for (i, &val) in samples.iter().enumerate() {
                let x = offset + i as f64;
                let amp = val.clamp(2.0, 100.0);
                // Fill vertical mirrored column in steps so the waveform has rich Braille density.
                let steps = ((amp / 8.0).ceil() as usize).max(1);
                for s in 0..=steps {
                    let y = (s as f64 / steps as f64) * amp;
                    if val >= 85.0 {
                        hot_pts.push((x, y));
                        hot_pts.push((x, -y));
                    } else if val >= 60.0 {
                        warm_pts.push((x, y));
                        warm_pts.push((x, -y));
                    } else {
                        calm_pts.push((x, y));
                        calm_pts.push((x, -y));
                    }
                }
            }

            if !calm_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &calm_pts,
                    color: BUTTER,
                });
            }
            if !warm_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &warm_pts,
                    color: AMBER,
                });
            }
            if !hot_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &hot_pts,
                    color: CORAL,
                });
            }
        });

    frame.render_widget(canvas, area);
}

fn draw_cores_and_power(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let title = Line::from(vec![Span::styled(
        format!(" ▸ CORES ({}) & POWER ", app.status.cpu_count),
        Style::default().fg(BUTTER).add_modifier(Modifier::BOLD),
    )]);
    let block = card_block(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();
    let cores = &app.status.per_core_usage;
    let two_cols = inner.width >= 34 && cores.len() >= 4;
    let bar_len = if two_cols {
        (usize::from(inner.width).saturating_sub(20) / 2).clamp(4, 12)
    } else {
        usize::from(inner.width).saturating_sub(12).clamp(6, 20)
    };

    if two_cols {
        let half = cores.len().div_ceil(2);
        for row_idx in 0..half {
            let mut spans = Vec::new();
            let left_val = f64::from(cores[row_idx]).clamp(0.0, 100.0);
            spans.push(Span::styled(
                format!("C{row_idx:<2} "),
                Style::default().fg(SAGE),
            ));
            spans.extend(mini_bar_spans(left_val, bar_len));
            spans.push(Span::styled(
                format!("{left_val:>4.0}%  "),
                Style::default().fg(level_color(left_val)),
            ));

            if let Some(&right_raw) = cores.get(row_idx + half) {
                let right_val = f64::from(right_raw).clamp(0.0, 100.0);
                spans.push(Span::styled(
                    format!("C{:<2} ", row_idx + half),
                    Style::default().fg(SAGE),
                ));
                spans.extend(mini_bar_spans(right_val, bar_len));
                spans.push(Span::styled(
                    format!("{right_val:>4.0}%"),
                    Style::default().fg(level_color(right_val)),
                ));
            }
            lines.push(Line::from(spans));
        }
    } else {
        for (idx, &raw) in cores.iter().enumerate() {
            let val = f64::from(raw).clamp(0.0, 100.0);
            let mut spans = vec![Span::styled(
                format!("C{idx:<2} "),
                Style::default().fg(SAGE),
            )];
            spans.extend(mini_bar_spans(val, bar_len));
            spans.push(Span::styled(
                format!(" {val:>4.0}%"),
                Style::default().fg(level_color(val)),
            ));
            lines.push(Line::from(spans));
        }
    }

    if let Some(ref bat) = app.status.battery {
        lines.push(Line::raw(""));
        let power = bat
            .power_watts
            .map(|w| format!(" · {w:.1}W"))
            .unwrap_or_default();
        let mut bat_spans = vec![Span::styled(
            "BAT ",
            Style::default().fg(BUTTER).add_modifier(Modifier::BOLD),
        )];
        bat_spans.extend(battery_bar_spans(bat.percent, bar_len.max(8)));
        bat_spans.push(Span::styled(
            format!(" {:>3}% ", bat.percent),
            Style::default()
                .fg(battery_color(bat.percent))
                .add_modifier(Modifier::BOLD),
        ));
        bat_spans.push(Span::styled(
            format!("{}{}", bat.status, power),
            Style::default().fg(SAGE),
        ));
        lines.push(Line::from(bat_spans));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_memory_and_storage(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let mem = &app.status.memory;
    let used_pct = ratio_percent(mem.used_bytes, mem.total_bytes);
    let cache_pct = ratio_percent(mem.cached_bytes, mem.total_bytes);
    let avail_pct = ratio_percent(mem.available_bytes, mem.total_bytes);

    let title = Line::from(vec![
        Span::styled(
            " ▸ MEMORY & STORAGE ",
            Style::default().fg(BUTTER).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{} ", format_bytes(mem.total_bytes)),
            Style::default().fg(SAGE),
        ),
    ]);
    let block = card_block(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let bar_w = usize::from(inner.width).saturating_sub(28).clamp(8, 22);
    let mut lines = Vec::new();

    // RAM Used
    let mut used_row = vec![Span::styled(
        "USED  ",
        Style::default().fg(BUTTER).add_modifier(Modifier::BOLD),
    )];
    used_row.extend(mini_bar_spans(used_pct, bar_w));
    used_row.push(Span::styled(
        format!(" {:>4.1}% ", used_pct),
        Style::default()
            .fg(level_color(used_pct))
            .add_modifier(Modifier::BOLD),
    ));
    used_row.push(Span::styled(
        format_bytes(mem.used_bytes),
        Style::default().fg(BUTTER),
    ));
    lines.push(Line::from(used_row));

    // RAM Cached
    let mut cache_row = vec![Span::styled("CACHE ", Style::default().fg(SAGE))];
    cache_row.extend(colored_bar_spans(cache_pct, bar_w, MINT));
    cache_row.push(Span::styled(
        format!(" {:>4.1}% ", cache_pct),
        Style::default().fg(MINT),
    ));
    cache_row.push(Span::styled(
        format_bytes(mem.cached_bytes),
        Style::default().fg(SAGE),
    ));
    lines.push(Line::from(cache_row));

    // RAM Available
    let mut avail_row = vec![Span::styled("AVAIL ", Style::default().fg(SAGE))];
    avail_row.extend(colored_bar_spans(avail_pct, bar_w, BUTTER));
    avail_row.push(Span::styled(
        format!(" {:>4.1}% ", avail_pct),
        Style::default().fg(BUTTER),
    ));
    avail_row.push(Span::styled(
        format_bytes(mem.available_bytes),
        Style::default().fg(SAGE),
    ));
    lines.push(Line::from(avail_row));

    // Breathing room before Swap & Disks when vertical space allows
    let storage_rows = usize::from(mem.swap_total_bytes > 0) + app.status.disks.len();
    if usize::from(inner.height) > 3 + storage_rows {
        lines.push(Line::raw(""));
    }

    if mem.swap_total_bytes > 0 {
        let swap_pct = ratio_percent(mem.swap_used_bytes, mem.swap_total_bytes);
        let mut s = vec![Span::styled("SWAP  ", Style::default().fg(SAGE))];
        s.extend(mini_bar_spans(swap_pct, bar_w));
        s.push(Span::styled(
            format!(" {:>4.1}% ", swap_pct),
            Style::default().fg(level_color(swap_pct)),
        ));
        s.push(Span::styled(
            format_bytes(mem.swap_used_bytes),
            Style::default().fg(SAGE),
        ));
        lines.push(Line::from(s));
    }

    for disk in &app.status.disks {
        let used = disk.total_bytes.saturating_sub(disk.available_bytes);
        let pct = ratio_percent(used, disk.total_bytes);
        let mount = truncate(&disk.mount_point, 5);
        let mut d = vec![Span::styled(
            format!("{mount:<5} "),
            Style::default().fg(BUTTER).add_modifier(Modifier::BOLD),
        )];
        d.extend(mini_bar_spans(pct, bar_w));
        d.push(Span::styled(
            format!(" {:>4.1}% ", pct),
            Style::default().fg(level_color(pct)),
        ));
        d.push(Span::styled(
            format!("{} free", format_bytes(disk.available_bytes)),
            Style::default().fg(SAGE),
        ));
        lines.push(Line::from(d));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_dev_environment(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let title = Line::from(vec![Span::styled(
        " ▸ DEV ENVIRONMENT ",
        Style::default().fg(BUTTER).add_modifier(Modifier::BOLD),
    )]);
    let block = card_block(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let max_val = usize::from(inner.width).saturating_sub(11).max(8);
    let mut lines = Vec::new();

    // Network
    let net_str = app
        .status
        .network
        .as_ref()
        .map(|n| format!("{} · {}", n.interface, n.ipv4))
        .unwrap_or_else(|| String::from("offline / local"));
    lines.push(Line::from(vec![
        Span::styled("NET       ", Style::default().fg(SAGE)),
        Span::styled(truncate(&net_str, max_val), Style::default().fg(MINT)),
    ]));

    // Listening Ports (up to 2 compact lines so devs see active services immediately)
    if app.status.listening_ports.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("PORTS     ", Style::default().fg(SAGE)),
            Span::styled("none listening", Style::default().fg(SAGE)),
        ]));
    } else {
        for (row_i, chunk) in app.status.listening_ports.chunks(2).take(3).enumerate() {
            let mut spans = vec![Span::styled(
                if row_i == 0 {
                    "PORTS     "
                } else {
                    "          "
                },
                Style::default().fg(SAGE),
            )];
            for (idx, p) in chunk.iter().enumerate() {
                if idx > 0 {
                    spans.push(Span::styled(" · ", Style::default().fg(BORDER)));
                }
                let proc_name = p.process.as_deref().unwrap_or("tcp");
                spans.push(Span::styled(
                    format!(":{}", p.port),
                    Style::default().fg(BUTTER).add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    format!(" {}", truncate(proc_name, 11)),
                    Style::default().fg(SAGE),
                ));
            }
            lines.push(Line::from(spans));
        }
    }

    // Podman / Toolbox Containers
    if app.status.containers.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("PODMAN    ", Style::default().fg(SAGE)),
            Span::styled("0 running (podman / toolbox)", Style::default().fg(SAGE)),
        ]));
    } else {
        let names: Vec<String> = app
            .status
            .containers
            .iter()
            .map(|c| {
                if c.is_toolbox {
                    format!("{} [tb]", c.name)
                } else {
                    c.name.clone()
                }
            })
            .collect();
        let summary = format!("{} up · {}", app.status.containers.len(), names.join(", "));
        lines.push(Line::from(vec![
            Span::styled("PODMAN    ", Style::default().fg(SAGE)),
            Span::styled(truncate(&summary, max_val), Style::default().fg(BUTTER)),
        ]));
    }

    // Systemd user health
    if app.status.failed_user_units.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("SYSTEMD   ", Style::default().fg(SAGE)),
            Span::styled("✓ all user units healthy", Style::default().fg(MINT)),
        ]));
    } else {
        let failed = format!(
            "▲ {} failed: {}",
            app.status.failed_user_units.len(),
            app.status.failed_user_units.join(", ")
        );
        lines.push(Line::from(vec![
            Span::styled("SYSTEMD   ", Style::default().fg(SAGE)),
            Span::styled(truncate(&failed, max_val), Style::default().fg(AMBER)),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_processes(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    let sort_label = match app.sort_mode {
        SortMode::Memory => "sort: RAM ▼",
        SortMode::Cpu => "sort: CPU ▼",
    };

    let visible = app.visible_processes();
    let visible_len = visible.len();
    let selected_pos = app.table_state.selected().map(|i| i + 1).unwrap_or(0);
    let total_procs = app
        .status
        .total_process_count
        .max(app.status.top_memory_processes.len());

    let mut left_spans = vec![
        Span::styled(
            " ▸ PROCESSES ",
            Style::default().fg(BUTTER).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("[{sort_label}] "), Style::default().fg(MINT)),
    ];
    if app.filter_active || !app.filter_query.is_empty() {
        let cursor = if app.filter_active { "█" } else { "" };
        left_spans.push(Span::styled(
            format!(" /{}{cursor} ", app.filter_query),
            Style::default()
                .fg(FOREST)
                .bg(BUTTER)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let title_left = Line::from(left_spans);

    let count_label = if !app.filter_query.is_empty() {
        format!(" {selected_pos}/{visible_len} filtered ({total_procs} total) ")
    } else {
        format!(" {selected_pos}/{total_procs} ")
    };
    let title_right = Line::from(vec![Span::styled(count_label, Style::default().fg(SAGE))]);

    let block = card_block(title_left).title_bottom(title_right.alignment(Alignment::Right));

    let total_ram = app.status.memory.total_bytes;
    let rows: Vec<Row<'_>> = visible
        .into_iter()
        .map(|p| {
            let share = ratio_percent(p.memory_bytes, total_ram);
            Row::new(vec![
                Cell::from(format!("{:>6}", p.pid)).style(Style::default().fg(SAGE)),
                Cell::from(truncate(&p.name, 22)).style(Style::default().fg(BUTTER)),
                Cell::from(share_bar_string(share))
                    .style(Style::default().fg(level_color(share * 2.5))),
                Cell::from(format!("{:>9}", format_bytes(p.memory_bytes)))
                    .style(Style::default().fg(BUTTER).add_modifier(Modifier::BOLD)),
                Cell::from(format!("{:>5.1}%", p.cpu_usage_percent))
                    .style(Style::default().fg(level_color(f64::from(p.cpu_usage_percent)))),
            ])
        })
        .collect();

    let header = Row::new(vec![
        Cell::from("   PID"),
        Cell::from("PROCESS"),
        Cell::from("SHARE"),
        Cell::from("      RAM"),
        Cell::from("  CPU%"),
    ])
    .style(Style::default().fg(SAGE).add_modifier(Modifier::BOLD));

    let table = Table::new(
        rows,
        [
            Constraint::Length(7),
            Constraint::Min(14),
            Constraint::Length(9),
            Constraint::Length(10),
            Constraint::Length(7),
        ],
    )
    .header(header)
    .block(block)
    .row_highlight_style(
        Style::default()
            .bg(FOREST)
            .fg(BUTTER)
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▸");

    frame.render_stateful_widget(table, area, &mut app.table_state);
}

fn draw_footer_bar(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let key = |k: &str| {
        Span::styled(
            format!(" {k} "),
            Style::default()
                .fg(FOREST)
                .bg(BUTTER)
                .add_modifier(Modifier::BOLD),
        )
    };
    let desc = |d: &str| Span::styled(format!(" {d}  "), Style::default().fg(BUTTER).bg(FOREST));

    if app.filter_active {
        let line = Line::from(vec![
            Span::styled(" ", Style::default().bg(FOREST)),
            key("FILTER"),
            Span::styled(
                format!(" {}█  ", app.filter_query),
                Style::default()
                    .fg(BUTTER)
                    .bg(FOREST)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "[Enter] apply · [Esc] clear",
                Style::default().fg(SAGE).bg(FOREST),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(line).style(Style::default().bg(FOREST)),
            area,
        );
        return;
    }

    if let Some(ref toast) = app.toast {
        let fg = if toast.is_error { CORAL } else { MINT };
        let line = Line::from(vec![Span::styled(
            format!(" {} ", toast.message),
            Style::default()
                .fg(fg)
                .bg(FOREST)
                .add_modifier(Modifier::BOLD),
        )]);
        frame.render_widget(
            Paragraph::new(line).style(Style::default().bg(FOREST)),
            area,
        );
        return;
    }

    let line = Line::from(vec![
        Span::styled(" ", Style::default().bg(FOREST)),
        key("q"),
        desc("quit"),
        key("/"),
        desc("filter"),
        key("↵"),
        desc("inspect"),
        key("x"),
        desc("kill"),
        key("m"),
        desc(if app.sort_mode == SortMode::Memory {
            "RAM*"
        } else {
            "RAM"
        }),
        key("c"),
        desc(if app.sort_mode == SortMode::Cpu {
            "CPU*"
        } else {
            "CPU"
        }),
        key("+/-"),
        desc("speed"),
    ]);

    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(FOREST)),
        area,
    );
}

fn draw_inspect_overlay(frame: &mut Frame<'_>, area: Rect, detail: &ProcessDetail, app: &App) {
    let popup = centered_rect(76, 55, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        format!(" ◆ INSPECT · {} (PID {}) ", detail.name, detail.pid),
        Style::default()
            .fg(FOREST)
            .bg(BUTTER)
            .add_modifier(Modifier::BOLD),
    )]);
    let footer = Line::from(vec![Span::styled(
        " [Esc/Enter] close · [x] SIGTERM ",
        Style::default().fg(SAGE),
    )]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BUTTER))
        .style(Style::default().bg(CANVAS))
        .title(title)
        .title_bottom(footer.alignment(Alignment::Right));

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let ports: Vec<String> = app
        .status
        .listening_ports
        .iter()
        .filter(|p| p.pid == Some(detail.pid))
        .map(|p| format!("{}:{}", p.address, p.port))
        .collect();

    let ppid = detail
        .parent_pid
        .map(|p| p.to_string())
        .unwrap_or_else(|| String::from("—"));
    let cwd = detail.cwd.as_deref().unwrap_or("unavailable");
    let exe = detail.exe.as_deref().unwrap_or("unavailable");
    let ports_text = if ports.is_empty() {
        String::from("none")
    } else {
        ports.join(", ")
    };

    let lines = vec![
        Line::from(vec![
            Span::styled("PID / PPID  ", Style::default().fg(SAGE)),
            Span::styled(
                format!("{} / {ppid}", detail.pid),
                Style::default().fg(BUTTER).add_modifier(Modifier::BOLD),
            ),
            Span::styled("   RAM  ", Style::default().fg(SAGE)),
            Span::styled(format_bytes(detail.memory_bytes), Style::default().fg(MINT)),
            Span::styled("   UP  ", Style::default().fg(SAGE)),
            Span::styled(
                format_uptime(detail.run_time_secs),
                Style::default().fg(BUTTER),
            ),
        ]),
        Line::from(vec![
            Span::styled("PORTS       ", Style::default().fg(SAGE)),
            Span::styled(ports_text, Style::default().fg(MINT)),
        ]),
        Line::from(vec![
            Span::styled("WORK DIR    ", Style::default().fg(SAGE)),
            Span::styled(cwd, Style::default().fg(BUTTER)),
        ]),
        Line::from(vec![
            Span::styled("EXECUTABLE  ", Style::default().fg(SAGE)),
            Span::styled(exe, Style::default().fg(SAGE)),
        ]),
        Line::raw(""),
        Line::from(Span::styled(
            "COMMAND LINE",
            Style::default().fg(SAGE).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(&detail.cmdline, Style::default().fg(BUTTER))),
    ];

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

fn draw_confirm_kill_overlay(frame: &mut Frame<'_>, area: Rect, pid: u32, name: &str) {
    let popup = centered_rect(60, 26, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        " ▲ CONFIRM SIGTERM ",
        Style::default()
            .fg(CANVAS)
            .bg(AMBER)
            .add_modifier(Modifier::BOLD),
    )]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(AMBER))
        .style(Style::default().bg(CANVAS))
        .title(title);

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled("Send ", Style::default().fg(SAGE)),
            Span::styled(
                "SIGTERM",
                Style::default().fg(CORAL).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" to ", Style::default().fg(SAGE)),
            Span::styled(
                format!("{name} (PID {pid})"),
                Style::default().fg(BUTTER).add_modifier(Modifier::BOLD),
            ),
            Span::styled("?", Style::default().fg(SAGE)),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::styled(
                " y ",
                Style::default()
                    .fg(CANVAS)
                    .bg(CORAL)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" Confirm    ", Style::default().fg(BUTTER)),
            Span::styled(
                " n / Esc ",
                Style::default()
                    .fg(FOREST)
                    .bg(BUTTER)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" Cancel", Style::default().fg(SAGE)),
        ]),
    ];

    frame.render_widget(
        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true }),
        inner,
    );
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

fn card_block(title: Line<'_>) -> Block<'_> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER))
        .style(Style::default().bg(CANVAS))
        .title(title)
}

fn mini_bar_spans(percent: f64, width: usize) -> Vec<Span<'static>> {
    colored_bar_spans(percent, width, level_color(percent.clamp(0.0, 100.0)))
}

fn colored_bar_spans(percent: f64, width: usize, color: Color) -> Vec<Span<'static>> {
    const PARTIALS: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];
    let clamped = percent.clamp(0.0, 100.0);
    let eighths = ((clamped / 100.0) * (width * 8) as f64).round() as usize;
    let full = (eighths / 8).min(width);
    let rem = if full == width { 0 } else { eighths % 8 };

    let mut filled = "█".repeat(full);
    if rem > 0 {
        filled.push(PARTIALS[rem]);
    }
    let empty = "─".repeat(width.saturating_sub(full + usize::from(rem > 0)));
    vec![
        Span::styled(filled, Style::default().fg(color)),
        Span::styled(empty, Style::default().fg(FOREST)),
    ]
}

fn battery_bar_spans(percent: u8, width: usize) -> Vec<Span<'static>> {
    let filled_count = ((f64::from(percent.min(100)) / 100.0) * width as f64).round() as usize;
    let filled_count = filled_count.min(width);
    let empty_count = width - filled_count;
    vec![
        Span::styled(
            "█".repeat(filled_count),
            Style::default().fg(battery_color(percent)),
        ),
        Span::styled("─".repeat(empty_count), Style::default().fg(FOREST)),
    ]
}

fn share_bar_string(percent: f64) -> String {
    const SLOTS: usize = 8;
    let scaled = ((percent / 35.0).clamp(0.0, 1.0) * SLOTS as f64).round() as usize;
    let lit = if percent > 0.2 { scaled.max(1) } else { 0 }.min(SLOTS);
    format!("{}{}", "▪".repeat(lit), "·".repeat(SLOTS - lit))
}

fn level_color(percent: f64) -> Color {
    if percent >= 85.0 {
        CORAL
    } else if percent >= 65.0 {
        AMBER
    } else {
        BUTTER
    }
}

fn temp_color(temp_c: f32) -> Color {
    if temp_c >= 80.0 {
        CORAL
    } else if temp_c >= 65.0 {
        AMBER
    } else {
        MINT
    }
}

fn battery_color(percent: u8) -> Color {
    if percent <= 20 {
        CORAL
    } else if percent <= 40 {
        AMBER
    } else {
        MINT
    }
}

fn ratio_percent(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (part as f64 / total as f64) * 100.0
    }
}

fn clean_os_name(raw: &str) -> String {
    raw.strip_prefix("Linux (")
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(raw)
        .to_string()
}

fn truncate(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars <= 1 {
        return "…".repeat(max_chars);
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cremlyn_core::{
        BatteryStats, ContainerInfo, DiskStats, ListeningPort, LoadAverage, MemoryStats,
        NetworkInfo,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn sample_status() -> SystemStatus {
        SystemStatus {
            hostname: String::from("fedora-box"),
            os_version: String::from("Linux (Fedora Linux 44)"),
            kernel_version: String::from("7.3.6-200.fc44.x86_64"),
            uptime_secs: 7_200,
            load_average: LoadAverage {
                one: 0.45,
                five: 0.39,
                fifteen: 0.31,
            },
            cpu_count: 8,
            cpu_usage_percent: 18.4,
            per_core_usage: vec![12.0, 24.0, 8.0, 31.0, 15.0, 19.0, 22.0, 16.0],
            cpu_temp_celsius: Some(58.0),
            memory: MemoryStats {
                total_bytes: 8 * 1024 * 1024 * 1024,
                used_bytes: 5 * 1024 * 1024 * 1024,
                available_bytes: 3 * 1024 * 1024 * 1024,
                cached_bytes: 2 * 1024 * 1024 * 1024,
                swap_total_bytes: 8 * 1024 * 1024 * 1024,
                swap_used_bytes: 2 * 1024 * 1024 * 1024,
            },
            battery: Some(BatteryStats {
                percent: 96,
                status: String::from("Full"),
                power_watts: Some(9.5),
            }),
            network: Some(NetworkInfo {
                interface: String::from("wlp0s20f3"),
                ipv4: String::from("192.168.1.58"),
            }),
            root_disk: Some(DiskStats {
                mount_point: String::from("/"),
                total_bytes: 500 * 1024 * 1024 * 1024,
                available_bytes: 320 * 1024 * 1024 * 1024,
            }),
            disks: vec![DiskStats {
                mount_point: String::from("/"),
                total_bytes: 500 * 1024 * 1024 * 1024,
                available_bytes: 320 * 1024 * 1024 * 1024,
            }],
            listening_ports: vec![ListeningPort {
                port: 5432,
                address: String::from("127.0.0.1"),
                process: Some(String::from("postgres")),
                pid: Some(1234),
            }],
            containers: vec![ContainerInfo {
                name: String::from("fedora-toolbox-44"),
                status: String::from("Up 1 hour"),
                image: String::from("fedora-toolbox:44"),
                is_toolbox: true,
            }],
            failed_user_units: Vec::new(),
            total_process_count: 185,
            top_memory_processes: vec![
                ProcessInfo {
                    pid: 100,
                    name: String::from("brave"),
                    memory_bytes: 1_200 * 1024 * 1024,
                    cpu_usage_percent: 4.5,
                },
                ProcessInfo {
                    pid: 200,
                    name: String::from("cargo"),
                    memory_bytes: 400 * 1024 * 1024,
                    cpu_usage_percent: 62.0,
                },
            ],
        }
    }

    #[test]
    fn tui_renders_full_dashboard_across_standard_and_compact_sizes()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = App::new(sample_status(), 1);
        for (w, h) in [(130, 36), (80, 24)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend)?;
            terminal.draw(|frame| draw_dashboard(frame, &mut app))?;

            let buf = terminal.backend().buffer();
            let rendered: String = buf.content().iter().map(|c| c.symbol()).collect();
            assert!(rendered.contains("CREMLYN"));
            assert!(rendered.contains("CPU WAVEFORM"));
            assert!(rendered.contains("MEMORY & STORAGE"));
            assert!(rendered.contains("DEV ENVIRONMENT"));
            assert!(rendered.contains("PROCESSES"));
        }
        Ok(())
    }

    #[test]
    fn app_navigation_sort_filter_and_speed_controls_behave_cleanly()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = App::new(sample_status(), 1);
        assert_eq!(app.visible_processes()[0].name, "brave");

        app.sort_mode = SortMode::Cpu;
        assert_eq!(app.visible_processes()[0].name, "cargo");

        // Filter by name and by PID
        app.filter_query = String::from("bra");
        app.clamp_selection();
        assert_eq!(app.visible_processes().len(), 1);
        assert_eq!(app.visible_processes()[0].name, "brave");

        app.filter_query = String::from("200");
        app.clamp_selection();
        assert_eq!(app.visible_processes().len(), 1);
        assert_eq!(app.visible_processes()[0].pid, 200);

        app.filter_query.clear();
        app.clamp_selection();

        app.move_selection(1);
        assert_eq!(app.table_state.selected(), Some(1));
        app.move_selection(50);
        assert_eq!(app.table_state.selected(), Some(1));
        app.select_first();
        assert_eq!(app.table_state.selected(), Some(0));

        app.faster();
        assert_eq!(app.interval(), Duration::from_millis(500));
        app.slower();
        assert_eq!(app.interval(), Duration::from_millis(1_000));

        // Verify overlays render cleanly without panicking
        app.overlay = Overlay::Inspect(ProcessDetail {
            pid: 100,
            parent_pid: Some(1),
            name: String::from("brave"),
            cmdline: String::from("/usr/bin/brave-browser --enable-features=UseOzonePlatform"),
            cwd: Some(String::from("/home/cee")),
            exe: Some(String::from("/usr/bin/brave-browser")),
            memory_bytes: 1_200 * 1024 * 1024,
            run_time_secs: 600,
        });
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains("INSPECT"));

        app.overlay = Overlay::ConfirmKill {
            pid: 100,
            name: String::from("brave"),
        };
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let confirm_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(confirm_rendered.contains("CONFIRM SIGTERM"));
        Ok(())
    }
}
