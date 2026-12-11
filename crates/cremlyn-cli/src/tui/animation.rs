use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use anyhow::Result;
use cremlyn_core::{BottleneckKind, GpuCollector, LiveCollector};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use super::telemetry::ratio_percent;
use super::theme::{ThemeId, active_theme, palette};
use super::{
    App, BootSample, DIAMOND_PULSE, DIAMOND_WAVE, Overlay, TUI_PROCESS_LIMIT, centered_fixed_rect,
    draw_dashboard,
};

const SPLASH_DURATION: Duration = Duration::from_millis(2_600);
const SPLASH_FADE_DURATION: Duration = Duration::from_millis(720);
const SPLASH_FRAME_MS: u64 = 25;
const DASHBOARD_ENTRANCE_DURATION: Duration = Duration::from_millis(1_100);
const TAB_REVEAL_DURATION: Duration = Duration::from_millis(560);
const OVERLAY_REVEAL_DURATION: Duration = Duration::from_millis(480);
const EXIT_FADE_DURATION: Duration = Duration::from_millis(520);
pub(super) const DASHBOARD_ENTRANCE_FRAME_MS: u64 = 20;
const VISUAL_TICK_MS: u64 = 50;
pub(super) const SPLASH_LOGO: &[&str] = &[
    "▄█████▄ ██████▄ ▄██████ ██▄   ▄██ ██     ██    ██ ██▄   ██ ",
    "██░░░░░░██░░░██░██░░░░░░████▄████░██░     ▀█▄▄█▀░░██▀█▄ ██░",
    "██░     █████▀░░█████▀  ██░▀█▀░██░██░      ░██░░░ ██░▀█▄██░",
    "██░     ██░░▀█▄ ██░░░░░ ██░ ░░░██░██░       ██░   ██░ ░▀██░",
    "▀█████▀ ██░  ██░▀██████ ██░    ██░▀█████    ██░   ██░   ██░",
    " ░░░░░░░ ░░   ░░ ░░░░░░░ ░░     ░░ ░░░░░░    ░░    ░░    ░░",
];

pub(super) fn play_exit_dissolve(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
) -> Result<()> {
    let start = Instant::now();
    loop {
        let elapsed = start.elapsed();
        if elapsed >= EXIT_FADE_DURATION {
            break;
        }
        let fade = (elapsed.as_secs_f64() / EXIT_FADE_DURATION.as_secs_f64()).clamp(0.0, 1.0);
        let smooth_fade = fade * fade * (3.0 - 2.0 * fade);
        terminal.draw(|frame| {
            let area = frame.area();
            draw_dashboard(frame, app);
            apply_pixel_reveal(frame.buffer_mut(), area, 1.0 - smooth_fade);
        })?;
        if event::poll(Duration::from_millis(DASHBOARD_ENTRANCE_FRAME_MS))? {
            while event::poll(Duration::ZERO)? {
                let _ = event::read()?;
            }
            break;
        }
    }
    Ok(())
}

pub(super) fn play_splash_screen(
    terminal: &mut ratatui::DefaultTerminal,
    boot_rx: &Receiver<BootSample>,
) -> Result<Option<BootSample>> {
    let start = Instant::now();
    let mut frame_idx: usize = 0;
    let mut boot: Option<BootSample> = None;
    let mut user_skipped = false;
    let mut fade_start: Option<Instant> = None;

    loop {
        if boot.is_none() {
            match boot_rx.try_recv() {
                Ok(sample) => boot = Some(sample),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    let mut collector = LiveCollector::new(TUI_PROCESS_LIMIT);
                    let mut gpu_collector = GpuCollector::new();
                    let initial = collector.sample(true);
                    let gpus = gpu_collector.sample(true);
                    boot = Some(BootSample {
                        collector,
                        gpu_collector,
                        initial,
                        gpus,
                    });
                }
            }
        }

        let elapsed = start.elapsed();
        if fade_start.is_none() && (elapsed >= SPLASH_DURATION || user_skipped) && boot.is_some() {
            fade_start = Some(Instant::now());
        }

        let fade = match fade_start {
            Some(fs) => {
                let fade_elapsed = fs.elapsed();
                if fade_elapsed >= SPLASH_FADE_DURATION {
                    return Ok(boot);
                }
                (fade_elapsed.as_secs_f64() / SPLASH_FADE_DURATION.as_secs_f64()).clamp(0.0, 1.0)
            }
            None => 0.0,
        };

        let progress = if fade_start.is_some() {
            1.0
        } else {
            (elapsed.as_secs_f64() / SPLASH_DURATION.as_secs_f64()).clamp(0.0, 1.0)
        };

        let telemetry_ready = boot.is_some();
        let hostname = boot.as_ref().map(|b| b.initial.hostname.as_str());
        terminal.draw(|frame| {
            draw_splash(frame, progress, fade, frame_idx, telemetry_ready, hostname);
        })?;

        if event::poll(Duration::from_millis(SPLASH_FRAME_MS))? {
            loop {
                if let Event::Key(key) = event::read()?
                    && key.kind == KeyEventKind::Press
                {
                    if key.code == KeyCode::Char('q')
                        || (key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL))
                    {
                        return Ok(None);
                    }
                    // Second key press during fade-out jumps straight into the dashboard.
                    if fade_start.is_some() && boot.is_some() {
                        return Ok(boot);
                    }
                    user_skipped = true;
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }

        frame_idx = frame_idx.wrapping_add(1);
    }
}

pub(super) fn lerp_color(from: Color, to: Color, t: f64) -> Color {
    let t = t.clamp(0.0, 1.0);
    match (from, to) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let mix = |a: u8, b: u8| -> u8 {
                (f64::from(a) + (f64::from(b) - f64::from(a)) * t)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            Color::Rgb(mix(r1, r2), mix(g1, g2), mix(b1, b2))
        }
        _ => {
            if t < 0.5 {
                from
            } else {
                to
            }
        }
    }
}

pub(super) fn draw_splash(
    frame: &mut Frame<'_>,
    progress: f64,
    fade: f64,
    frame_idx: usize,
    telemetry_ready: bool,
    hostname: Option<&str>,
) {
    let area = frame.area();
    frame.render_widget(
        Block::default().style(Style::default().bg(palette().canvas)),
        area,
    );

    let fade = fade.clamp(0.0, 1.0);
    let tone = |color: Color| -> Color { lerp_color(color, palette().canvas, fade) };

    let wave = DIAMOND_WAVE[frame_idx % DIAMOND_WAVE.len()];
    let pulse = DIAMOND_PULSE[(frame_idx / 2) % DIAMOND_PULSE.len()];
    let compact_logo = area.width < 63 || area.height < 19;
    let bar_width = (area.width.saturating_sub(14) as usize).clamp(16, 48);

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(16);
    if compact_logo {
        lines.push(Line::from(vec![
            Span::styled(
                format!("{pulse} "),
                Style::default().fg(tone(palette().mint)),
            ),
            Span::styled(
                format!("CREMLYN OBSERVATORY · v{}", env!("CARGO_PKG_VERSION")),
                Style::default()
                    .fg(tone(palette().sage))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {pulse}"),
                Style::default().fg(tone(palette().mint)),
            ),
        ]));
    } else {
        lines.push(Line::from(vec![
            Span::styled("░▒▓ ", Style::default().fg(tone(palette().forest))),
            Span::styled(
                format!("{pulse} "),
                Style::default().fg(tone(palette().mint)),
            ),
            Span::styled(
                format!("CREMLYN OBSERVATORY · v{}", env!("CARGO_PKG_VERSION")),
                Style::default()
                    .fg(tone(palette().sage))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {pulse}"),
                Style::default().fg(tone(palette().mint)),
            ),
            Span::styled(" ▓▒░", Style::default().fg(tone(palette().forest))),
        ]));
    }
    lines.push(Line::raw(""));

    if compact_logo {
        let color = if progress >= 0.6 {
            palette().butter
        } else {
            palette().mint
        };
        lines.push(Line::from(Span::styled(
            format!("{pulse}  C R E M L Y N  {pulse}"),
            Style::default()
                .fg(tone(color))
                .add_modifier(Modifier::BOLD),
        )));
    } else {
        // Materialize the sculpted wordmark via a 4x4 Bayer pixel wipe and isometric drop-shadow.
        const BAYER_4X4: [[u8; 4]; 4] =
            [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
        let p = progress.clamp(0.0, 1.0);
        let ease = p * p * (3.0 - 2.0 * p);
        let sweep = ease * 1.26;
        let glint = ((frame_idx % 28) as f64) / 20.0 - 0.2;
        for (row_idx, row_text) in SPLASH_LOGO.iter().enumerate() {
            let char_count = row_text.chars().count().max(1);
            let spans: Vec<Span<'static>> = row_text
                .chars()
                .enumerate()
                .map(|(col, ch)| {
                    if ch == ' ' {
                        return Span::raw(" ");
                    }
                    let nx = col as f64 / char_count as f64;
                    let ny = row_idx as f64 / 6.0;
                    let dither = f64::from(BAYER_4X4[row_idx & 3][col & 3]) / 16.0;
                    let threshold = 0.66 * (0.82 * nx + 0.18 * ny) + 0.34 * dither;

                    if ch == '░' {
                        return if progress >= 0.82 || sweep >= threshold {
                            Span::styled("░", Style::default().fg(tone(palette().forest)))
                        } else {
                            Span::raw(" ")
                        };
                    }

                    if progress >= 0.82 {
                        let diag = nx * 0.85 + ny * 0.15;
                        let color = if (diag - glint).abs() < 0.06 {
                            palette().mint
                        } else {
                            palette().butter
                        };
                        return Span::styled(
                            ch.to_string(),
                            Style::default()
                                .fg(tone(color))
                                .add_modifier(Modifier::BOLD),
                        );
                    }

                    if sweep >= threshold {
                        let edge_glow = sweep - threshold < 0.14;
                        let color = if edge_glow {
                            palette().butter
                        } else {
                            palette().mint
                        };
                        Span::styled(
                            ch.to_string(),
                            Style::default()
                                .fg(tone(color))
                                .add_modifier(Modifier::BOLD),
                        )
                    } else if sweep >= threshold - 0.18 {
                        let edge = (sweep - (threshold - 0.18)) / 0.18;
                        let (sym, color) = if edge > 0.68 {
                            ("◈", palette().butter)
                        } else if edge > 0.36 {
                            ("▓", palette().mint)
                        } else {
                            ("▒", palette().border)
                        };
                        Span::styled(sym, Style::default().fg(tone(color)))
                    } else {
                        Span::styled("·", Style::default().fg(tone(palette().forest)))
                    }
                })
                .collect();
            lines.push(Line::from(spans));
        }
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "Linux System & Dev Workspace Observatory",
        Style::default().fg(tone(palette().sage)),
    )));
    lines.push(Line::raw(""));

    let filled = ((progress * bar_width as f64).round() as usize).min(bar_width);
    let pct = (progress * 100.0).round() as u8;
    let tip = usize::from(filled > 0 && filled < bar_width);
    let mint_len = filled.saturating_sub(tip);
    let rest_len = bar_width.saturating_sub(filled);
    lines.push(Line::from(vec![
        Span::styled(
            "━".repeat(mint_len),
            Style::default().fg(tone(palette().mint)),
        ),
        Span::styled(
            if tip == 1 { "◆" } else { "" },
            Style::default().fg(tone(palette().butter)),
        ),
        Span::styled(
            "─".repeat(rest_len),
            Style::default().fg(tone(palette().forest)),
        ),
        Span::styled(
            format!(" {pct:>3}%"),
            Style::default()
                .fg(tone(palette().butter))
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::raw(""));

    let stage1 = if telemetry_ready {
        let host = hostname.unwrap_or("workstation");
        Line::from(vec![
            Span::styled(
                "✓ ",
                Style::default()
                    .fg(tone(palette().mint))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("Live host telemetry ready ({host})"),
                Style::default().fg(tone(palette().sage)),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(
                format!("{wave} "),
                Style::default().fg(tone(palette().butter)),
            ),
            Span::styled(
                "Sampling live CPU & process deltas...",
                Style::default().fg(tone(palette().butter)),
            ),
        ])
    };
    let stage2 = if progress >= 0.62 {
        Line::from(vec![
            Span::styled(
                "✓ ",
                Style::default()
                    .fg(tone(palette().mint))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "GPU adapters & thermal sensors linked",
                Style::default().fg(tone(palette().sage)),
            ),
        ])
    } else if progress >= 0.25 {
        Line::from(vec![
            Span::styled(
                format!("{wave} "),
                Style::default().fg(tone(palette().butter)),
            ),
            Span::styled(
                "Probing GPU adapters & sensors...",
                Style::default().fg(tone(palette().butter)),
            ),
        ])
    } else {
        Line::from(Span::styled(
            "· GPU adapters & thermal sensors",
            Style::default().fg(tone(palette().forest)),
        ))
    };
    let stage3 = if progress >= 0.90 {
        Line::from(vec![
            Span::styled(
                "◆ ",
                Style::default()
                    .fg(tone(palette().butter))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Entering Cremlyn dashboard",
                Style::default()
                    .fg(tone(palette().butter))
                    .add_modifier(Modifier::BOLD),
            ),
        ])
    } else if progress >= 0.55 {
        Line::from(vec![
            Span::styled(
                format!("{wave} "),
                Style::default().fg(tone(palette().butter)),
            ),
            Span::styled(
                "Loading SQLite history & workspaces...",
                Style::default().fg(tone(palette().butter)),
            ),
        ])
    } else {
        Line::from(Span::styled(
            "· SQLite history & workspace tree",
            Style::default().fg(tone(palette().forest)),
        ))
    };

    lines.push(stage1);
    lines.push(stage2);
    lines.push(stage3);

    let content_h = (lines.len() as u16).min(area.height);
    let content_w = area.width.saturating_sub(2).min(68).max(area.width.min(24));
    let popup = centered_fixed_rect(content_w, content_h, area);
    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), popup);
    if active_theme() == ThemeId::PrismRainbow {
        apply_rainbow_pass(frame.buffer_mut(), area, frame_idx as f64 * 0.8, fade);
    }
}

fn rainbow_rgb(t: f64) -> Color {
    let tau = std::f64::consts::TAU;
    let wave = |offset: f64| -> u8 {
        let v = 0.5 + 0.5 * (tau * (t + offset)).cos();
        (78.0 + v * 177.0).round().clamp(0.0, 255.0) as u8
    };
    Color::Rgb(wave(0.0), wave(0.333), wave(0.667))
}

fn is_rainbow_symbol(sym: &str) -> bool {
    let Some(ch) = sym.chars().next() else {
        return false;
    };
    if ('\u{2800}'..='\u{28FF}').contains(&ch) {
        return ch != '\u{2800}';
    }
    matches!(
        ch,
        '╭' | '─'
            | '╮'
            | '│'
            | '╰'
            | '╯'
            | '╔'
            | '═'
            | '╗'
            | '╚'
            | '╝'
            | '║'
            | '━'
            | '▀'
            | '▄'
            | '█'
            | '░'
            | '▒'
            | '▓'
            | '▰'
            | '▁'
            | '▂'
            | '▃'
            | '▅'
            | '▆'
            | '▇'
            | '◆'
            | '◈'
            | '◇'
            | '▸'
            | '●'
            | '✓'
            | '↑'
            | '↓'
    )
}

pub(super) fn apply_rainbow_pass(
    buf: &mut ratatui::buffer::Buffer,
    area: Rect,
    phase: f64,
    fade: f64,
) {
    let canvas = palette().canvas;
    let fade = fade.clamp(0.0, 1.0);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let Some(cell) = buf.cell_mut((x, y)) else {
                continue;
            };
            if cell.fg == canvas || !is_rainbow_symbol(cell.symbol()) {
                continue;
            }
            let hue =
                ((f64::from(x) * 0.022) + (f64::from(y) * 0.045) - phase * 0.045).rem_euclid(1.0);
            let mut rgb = rainbow_rgb(hue);
            if fade > 0.0 {
                rgb = lerp_color(rgb, canvas, fade);
            }
            cell.set_fg(rgb);
        }
    }
}

enum RadialPixelState {
    ShowOverlay,
    Shimmer(&'static str, Color),
    ShowBg,
}

fn overlay_pixel_state(area: Rect, x: u16, y: u16, sweep: f64) -> RadialPixelState {
    const BAYER_4X4: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    let half_w = f64::from(area.width.max(1)) / 2.0;
    let half_h = f64::from(area.height.max(1)) / 2.0;
    let cx = f64::from(area.left()) + half_w;
    let cy = f64::from(area.top()) + half_h;
    let dx = ((f64::from(x) - cx).abs() / half_w).min(1.0);
    let dy = ((f64::from(y) - cy).abs() / half_h).min(1.0);
    let radial = (dx * 0.55 + dy * 0.45).clamp(0.0, 1.0);
    let dither = f64::from(BAYER_4X4[(y as usize) & 3][(x as usize) & 3]) / 16.0;
    let threshold = 0.60 * radial + 0.40 * dither;
    if sweep >= threshold {
        RadialPixelState::ShowOverlay
    } else if sweep >= threshold - 0.24 {
        let edge = (sweep - (threshold - 0.24)) / 0.24;
        if edge > 0.72 {
            RadialPixelState::Shimmer("◈", palette().butter)
        } else if edge > 0.46 {
            RadialPixelState::Shimmer("▓", palette().mint)
        } else if edge > 0.22 {
            RadialPixelState::Shimmer("▒", palette().border)
        } else {
            RadialPixelState::Shimmer("░", palette().forest)
        }
    } else {
        RadialPixelState::ShowBg
    }
}

pub(super) fn capture_overlay_cells(
    buf: &ratatui::buffer::Buffer,
    bg: &ratatui::buffer::Buffer,
    area: Rect,
) -> Vec<(u16, u16, ratatui::buffer::Cell)> {
    let mut cells = Vec::new();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let (Some(cell), Some(prev)) = (buf.cell((x, y)), bg.cell((x, y)))
                && cell != prev
            {
                cells.push((x, y, cell.clone()));
            }
        }
    }
    cells
}

pub(super) fn apply_overlay_pixel_reveal(
    buf: &mut ratatui::buffer::Buffer,
    bg: &ratatui::buffer::Buffer,
    area: Rect,
    progress: f64,
) {
    if area.width == 0 || area.height == 0 || progress >= 1.0 {
        return;
    }
    let sweep = progress.clamp(0.0, 1.0) * 1.24;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let (Some(cell), Some(prev)) = (buf.cell_mut((x, y)), bg.cell((x, y))) else {
                continue;
            };
            if cell == prev {
                continue;
            }
            match overlay_pixel_state(area, x, y, sweep) {
                RadialPixelState::ShowOverlay => {}
                RadialPixelState::Shimmer(glyph, color) => {
                    cell.set_symbol(glyph);
                    cell.set_fg(color);
                    cell.set_bg(palette().canvas);
                }
                RadialPixelState::ShowBg => *cell = prev.clone(),
            }
        }
    }
}

pub(super) fn apply_overlay_pixel_dissolve(
    buf: &mut ratatui::buffer::Buffer,
    cells: &[(u16, u16, ratatui::buffer::Cell)],
    area: Rect,
    close_progress: f64,
) {
    if area.width == 0 || area.height == 0 || close_progress >= 1.0 {
        return;
    }
    let sweep = (1.0 - close_progress.clamp(0.0, 1.0)) * 1.24;
    for (x, y, saved) in cells {
        let Some(cell) = buf.cell_mut((*x, *y)) else {
            continue;
        };
        match overlay_pixel_state(area, *x, *y, sweep) {
            RadialPixelState::ShowOverlay => *cell = saved.clone(),
            RadialPixelState::Shimmer(glyph, color) => {
                cell.set_symbol(glyph);
                cell.set_fg(color);
                cell.set_bg(palette().canvas);
            }
            RadialPixelState::ShowBg => {}
        }
    }
}

pub(super) fn apply_pixel_reveal(buf: &mut ratatui::buffer::Buffer, area: Rect, progress: f64) {
    const BAYER_4X4: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    if area.width == 0 || area.height == 0 || progress >= 1.0 {
        return;
    }

    let w = f64::from(area.width.max(1));
    let h = f64::from(area.height.max(1));
    let sweep = progress.clamp(0.0, 1.0) * 1.24;

    for y in area.top()..area.bottom() {
        let ny = f64::from(y - area.top()) / h;
        for x in area.left()..area.right() {
            let nx = f64::from(x - area.left()) / w;
            let dither = f64::from(BAYER_4X4[(y as usize) & 3][(x as usize) & 3]) / 16.0;
            let threshold = 0.54 * (0.65 * nx + 0.35 * ny) + 0.46 * dither;
            if sweep >= threshold {
                continue;
            }
            let Some(cell) = buf.cell_mut((x, y)) else {
                continue;
            };
            if sweep < threshold - 0.22 {
                cell.set_symbol(" ");
                cell.set_fg(palette().canvas);
                cell.set_bg(palette().canvas);
            } else {
                let edge = (sweep - (threshold - 0.22)) / 0.22;
                let (glyph, color) = if edge > 0.68 {
                    let sym = if ((x as usize) ^ (y as usize)).is_multiple_of(3) {
                        "◈"
                    } else {
                        "▓"
                    };
                    (sym, palette().butter)
                } else if edge > 0.32 {
                    ("▒", palette().mint)
                } else {
                    ("░", palette().forest)
                };
                cell.set_symbol(glyph);
                cell.set_fg(color);
                cell.set_bg(palette().canvas);
            }
        }
    }
}

impl App {
    pub(super) fn start_entrance_animation(&mut self) {
        self.animations_enabled = true;
        self.entrance_start = Some(Instant::now());
    }

    fn anim_progress(slot: Option<Instant>, dur: Duration) -> Option<f64> {
        let elapsed = slot?.elapsed();
        (elapsed < dur).then(|| {
            let t = (elapsed.as_secs_f64() / dur.as_secs_f64()).clamp(0.0, 1.0);
            // Smoothstep easing so pixel wipes accelerate gently and settle softly.
            t * t * (3.0 - 2.0 * t)
        })
    }

    pub(super) fn is_animating(&self) -> bool {
        Self::anim_progress(self.entrance_start, DASHBOARD_ENTRANCE_DURATION).is_some()
            || Self::anim_progress(self.tab_reveal_start, TAB_REVEAL_DURATION).is_some()
            || Self::anim_progress(self.overlay_reveal_start, OVERLAY_REVEAL_DURATION).is_some()
            || Self::anim_progress(self.overlay_close_start, OVERLAY_REVEAL_DURATION).is_some()
    }

    pub(super) fn refresh_animations(&mut self) {
        if Self::anim_progress(self.entrance_start, DASHBOARD_ENTRANCE_DURATION).is_none() {
            self.entrance_start = None;
        }
        if Self::anim_progress(self.tab_reveal_start, TAB_REVEAL_DURATION).is_none() {
            self.tab_reveal_start = None;
        }
        if Self::anim_progress(self.overlay_reveal_start, OVERLAY_REVEAL_DURATION).is_none() {
            self.overlay_reveal_start = None;
        }
        if self.overlay_close_start.is_some()
            && Self::anim_progress(self.overlay_close_start, OVERLAY_REVEAL_DURATION).is_none()
        {
            self.overlay_close_start = None;
            if matches!(self.overlay, Overlay::None) {
                self.last_overlay_cells.clear();
            }
        }
        let next_kind =
            (!matches!(self.overlay, Overlay::None)).then(|| std::mem::discriminant(&self.overlay));
        if next_kind != self.last_overlay_kind {
            if next_kind.is_some() {
                self.overlay_close_start = None;
                self.last_overlay_cells.clear();
                if self.animations_enabled {
                    self.overlay_reveal_start = Some(Instant::now());
                }
            } else {
                self.overlay_reveal_start = None;
                if self.animations_enabled && !self.last_overlay_cells.is_empty() {
                    self.overlay_close_start = Some(Instant::now());
                } else {
                    self.last_overlay_cells.clear();
                }
            }
            self.last_overlay_kind = next_kind;
        }
    }

    pub(super) fn entrance_progress(&self) -> Option<f64> {
        Self::anim_progress(self.entrance_start, DASHBOARD_ENTRANCE_DURATION)
    }

    pub(super) fn tab_reveal_progress(&self) -> Option<f64> {
        Self::anim_progress(self.tab_reveal_start, TAB_REVEAL_DURATION)
    }

    pub(super) fn overlay_reveal_progress(&self) -> Option<f64> {
        Self::anim_progress(self.overlay_reveal_start, OVERLAY_REVEAL_DURATION)
    }

    pub(super) fn overlay_close_progress(&self) -> Option<f64> {
        Self::anim_progress(self.overlay_close_start, OVERLAY_REVEAL_DURATION)
    }

    fn target_ram_pct(&self) -> f64 {
        ratio_percent(
            self.status.memory.used_bytes,
            self.status.memory.total_bytes,
        )
        .clamp(0.0, 100.0)
    }

    fn target_swap_pct(&self) -> f64 {
        if self.status.memory.swap_total_bytes == 0 {
            0.0
        } else {
            ratio_percent(
                self.status.memory.swap_used_bytes,
                self.status.memory.swap_total_bytes,
            )
            .clamp(0.0, 100.0)
        }
    }

    fn target_gpu_pct(&self) -> f64 {
        self.gpus.get(self.gpu_idx).map_or(0.0, |g| {
            if let Some(busy) = g.busy_percent {
                f64::from(busy).clamp(0.0, 100.0)
            } else if let (Some(cur), Some(max)) = (g.cur_freq_mhz, g.max_freq_mhz)
                && max > 0
            {
                ((f64::from(cur) / f64::from(max)) * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            }
        })
    }

    fn ease_metric(current: &mut f64, target: f64) {
        let diff = target - *current;
        if diff.abs() < 0.25 {
            *current = target;
        } else {
            *current += diff * 0.36;
        }
    }

    /// Advance smoothed dashboard gauges, decaying core peaks, and heartbeat/glow phase by one step.
    pub(super) fn step_visuals(&mut self) {
        self.ui_phase = self.ui_phase.wrapping_add(1);

        let target_cpu = f64::from(self.status.cpu_usage_percent).clamp(0.0, 100.0);
        let target_ram = self.target_ram_pct();
        let target_swap = self.target_swap_pct();
        let target_gpu = self.target_gpu_pct();
        Self::ease_metric(&mut self.disp_cpu, target_cpu);
        Self::ease_metric(&mut self.disp_ram, target_ram);
        Self::ease_metric(&mut self.disp_swap, target_swap);
        Self::ease_metric(&mut self.disp_gpu, target_gpu);

        let core_len = self.status.per_core_usage.len();
        if self.disp_cores.len() != core_len {
            self.disp_cores = self
                .status
                .per_core_usage
                .iter()
                .map(|&v| f64::from(v).clamp(0.0, 100.0))
                .collect();
            self.core_peaks = self.disp_cores.clone();
        } else {
            for (i, &raw) in self.status.per_core_usage.iter().enumerate() {
                let target = f64::from(raw).clamp(0.0, 100.0);
                Self::ease_metric(&mut self.disp_cores[i], target);
                let peak = &mut self.core_peaks[i];
                if self.disp_cores[i] >= *peak {
                    *peak = self.disp_cores[i];
                } else {
                    *peak = (*peak - 1.4).max(self.disp_cores[i]);
                }
            }
        }
    }

    pub(super) fn metrics_settling(&self) -> bool {
        let cpu_target = f64::from(self.status.cpu_usage_percent).clamp(0.0, 100.0);
        if (self.disp_cpu - cpu_target).abs() >= 0.25
            || (self.disp_ram - self.target_ram_pct()).abs() >= 0.25
            || (self.disp_swap - self.target_swap_pct()).abs() >= 0.25
            || (self.disp_gpu - self.target_gpu_pct()).abs() >= 0.25
        {
            return true;
        }
        self.status
            .per_core_usage
            .iter()
            .enumerate()
            .any(|(i, &raw)| {
                let target = f64::from(raw).clamp(0.0, 100.0);
                let cur = self.disp_cores.get(i).copied().unwrap_or(target);
                let peak = self.core_peaks.get(i).copied().unwrap_or(cur);
                (cur - target).abs() >= 0.25 || (peak - cur) >= 1.5
            })
    }

    pub(super) fn visual_cadence(&self) -> Duration {
        if self.is_animating() || self.metrics_settling() || active_theme() == ThemeId::PrismRainbow
        {
            Duration::from_millis(VISUAL_TICK_MS)
        } else if self.disp_cpu >= 65.0 || self.bottleneck.kind != BottleneckKind::Healthy {
            Duration::from_millis(120)
        } else if self.disp_cpu >= 25.0 {
            Duration::from_millis(220)
        } else {
            Duration::from_millis(380)
        }
    }

    pub(super) fn tick_visuals(&mut self) -> bool {
        let cadence = self.visual_cadence();
        if self.last_visual_step.elapsed() < cadence {
            return false;
        }
        self.last_visual_step = Instant::now();
        self.step_visuals();
        true
    }
}
