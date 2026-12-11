use std::collections::VecDeque;

use cremlyn_core::{BottleneckKind, ListeningPort};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::canvas::{Canvas, Line as CanvasLine, Points};
use ratatui::widgets::{Block, Cell, Paragraph, Row, Table, Wrap};

use super::processes::format_duration_ns;
use super::theme::palette;
use super::{
    App, DIAMOND_PULSE, HISTORY_CAP, SPEED_PRESETS_MS, card_block, is_user_or_dev_port,
    prioritized_ports, reactive_card_block, truncate, well_known_port_label,
};
use crate::ui::{format_bytes, format_uptime};

pub(super) fn draw_top_bar(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let os_clean = clean_os_name(&app.status.os_version);
    let health = if !app.active_alerts.is_empty() {
        let lbl = if app.active_alerts.len() == 1 {
            format!(" ▲ {} ", app.active_alerts[0].label)
        } else {
            format!(
                " ▲ {} ALERTS ({}) ",
                app.active_alerts.len(),
                app.active_alerts[0].label
            )
        };
        Span::styled(
            lbl,
            Style::default()
                .fg(palette().canvas)
                .bg(palette().coral)
                .add_modifier(Modifier::BOLD),
        )
    } else if app.status.failed_user_units.is_empty() {
        Span::styled(
            " ● HEALTHY ",
            Style::default()
                .fg(palette().mint)
                .bg(palette().forest)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            format!(" ▲ {} FAILED ", app.status.failed_user_units.len()),
            Style::default()
                .fg(palette().amber)
                .bg(palette().forest)
                .add_modifier(Modifier::BOLD),
        )
    };

    let pulse_glyph = DIAMOND_PULSE[app.ui_phase % DIAMOND_PULSE.len()];
    let pulse_color = if app.disp_cpu >= 85.0 {
        palette().coral
    } else if app.disp_cpu >= 65.0 {
        palette().amber
    } else {
        palette().mint
    };
    let left = Line::from(vec![
        Span::styled(
            " ◆ CREMLYN ",
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {pulse_glyph}"),
            Style::default()
                .fg(pulse_color)
                .bg(palette().forest)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {} ", app.status.hostname),
            Style::default()
                .fg(palette().butter)
                .bg(palette().forest)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("· {os_clean} · {} ", app.status.kernel_version),
            Style::default().fg(palette().sage).bg(palette().forest),
        ),
    ]);

    let right = Line::from(vec![
        health,
        Span::styled(
            format!(" · Up {} ", format_uptime(app.status.uptime_secs)),
            Style::default().fg(palette().butter).bg(palette().forest),
        ),
        Span::styled(
            format!("· {}ms ", SPEED_PRESETS_MS[app.speed_idx]),
            Style::default().fg(palette().sage).bg(palette().forest),
        ),
    ]);

    let bg = Block::default().style(Style::default().bg(palette().forest));
    frame.render_widget(bg, area);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(20), Constraint::Length(44)])
        .split(area);
    frame.render_widget(Paragraph::new(left), cols[0]);
    frame.render_widget(Paragraph::new(right).alignment(Alignment::Right), cols[1]);
}

pub(super) fn draw_cpu_waveform(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let cpu = app.disp_cpu.clamp(0.0, 100.0);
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
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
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
        Style::default().fg(palette().sage),
    )]);

    let radar_color = match app.bottleneck.kind {
        BottleneckKind::Healthy => palette().mint,
        BottleneckKind::CpuSaturation | BottleneckKind::ThermalThrottle => palette().amber,
        BottleneckKind::DiskIoStall
        | BottleneckKind::MemoryThrash
        | BottleneckKind::DStateFreeze => palette().coral,
    };
    let max_radar = usize::from(area.width).saturating_sub(18).max(16);
    let radar_msg = match &app.bottleneck.culprit {
        Some(culprit) => format!("{} · {culprit}", app.bottleneck.headline),
        None => app.bottleneck.headline.clone(),
    };
    let mut bottom_spans = vec![
        Span::styled(
            " ◆ RADAR: ",
            Style::default()
                .fg(radar_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{} ", truncate(&radar_msg, max_radar)),
            Style::default().fg(if app.bottleneck.kind == BottleneckKind::Healthy {
                palette().sage
            } else {
                palette().butter
            }),
        ),
    ];
    if app.peak_flight.is_some() {
        bottom_spans.push(Span::styled(
            " · [F] hitch ",
            Style::default()
                .fg(palette().amber)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let cpu_accent = if matches!(app.bottleneck.kind, BottleneckKind::DStateFreeze) || cpu >= 92.0 {
        Some(palette().coral)
    } else if matches!(
        app.bottleneck.kind,
        BottleneckKind::CpuSaturation | BottleneckKind::ThermalThrottle
    ) || cpu >= 82.0
        || app.status.cpu_temp_celsius.is_some_and(|t| t >= 85.0)
    {
        Some(palette().amber)
    } else {
        None
    };

    let block = reactive_card_block(title_left, cpu_accent, app.ui_phase)
        .title_top(title_right.alignment(Alignment::Right))
        .title_bottom(Line::from(bottom_spans).alignment(Alignment::Left));

    let samples: Vec<f64> = app.cpu_history.iter().copied().collect();
    let max_x = (HISTORY_CAP.saturating_sub(1)) as f64;
    let offset = HISTORY_CAP.saturating_sub(samples.len()) as f64;

    // Mirrored oscilloscope-style Braille waveform in Butter & Mint (inspired by btop's signature look).
    let canvas = Canvas::default()
        .block(block)
        .background_color(palette().canvas)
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
                color: palette().forest,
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
                    color: palette().butter,
                });
            }
            if !warm_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &warm_pts,
                    color: palette().amber,
                });
            }
            if !hot_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &hot_pts,
                    color: palette().coral,
                });
            }
        });

    frame.render_widget(canvas, area);
}

pub(super) fn draw_cores_and_power(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let title_left = Line::from(vec![Span::styled(
        format!(" ▸ CORES ({}) & POWER ", app.status.cpu_count),
        Style::default()
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )]);

    let mut right_spans = Vec::new();
    if let Some(mhz) = app.status.cpu_power.cur_freq_mhz {
        right_spans.push(Span::styled(
            format!(" {:.2} GHz", f64::from(mhz) / 1000.0),
            Style::default()
                .fg(palette().mint)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(ref gov) = app.status.cpu_power.governor {
        let prefix = if right_spans.is_empty() { " " } else { " · " };
        right_spans.push(Span::styled(
            format!("{prefix}{gov}"),
            Style::default().fg(palette().sage),
        ));
    }
    if !right_spans.is_empty() {
        right_spans.push(Span::raw(" "));
    }

    let core_hot = app.status.cpu_temp_celsius.is_some_and(|t| t >= 85.0)
        || app
            .status
            .per_core_usage
            .iter()
            .any(|&v| f64::from(v) >= 90.0);
    let core_accent = core_hot.then_some(palette().amber);

    let mut block = reactive_card_block(title_left, core_accent, app.ui_phase);
    if !right_spans.is_empty() {
        block = block.title_top(Line::from(right_spans).alignment(Alignment::Right));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let inner_w = usize::from(inner.width);
    let inner_h = usize::from(inner.height);
    let mut lines = Vec::new();
    let cores = &app.status.per_core_usage;
    let smoothed_core = |idx: usize, raw: f32| -> (f64, f64) {
        let fallback = f64::from(raw).clamp(0.0, 100.0);
        let val = app.disp_cores.get(idx).copied().unwrap_or(fallback);
        let peak = app.core_peaks.get(idx).copied().unwrap_or(val);
        (val, peak)
    };
    let two_cols = inner_w >= 34 && cores.len() >= 4;
    let bar_rows_needed = if two_cols {
        cores.len().div_ceil(2)
    } else {
        cores.len()
    };
    let reserve_power = usize::from(app.status.battery.is_some()) * 2;
    let use_heatmap =
        cores.len() > 12 || (cores.len() >= 4 && inner_h < bar_rows_needed + reserve_power);

    if use_heatmap && !cores.is_empty() {
        let grid_cols = if inner_w >= 48 {
            4
        } else if inner_w >= 36 {
            3
        } else {
            2
        };
        let cell_w = (inner_w / grid_cols).max(8);
        for row_idx in 0..cores.len().div_ceil(grid_cols) {
            let mut spans = Vec::new();
            for col_idx in 0..grid_cols {
                let core_idx = row_idx * grid_cols + col_idx;
                if let Some(&raw) = cores.get(core_idx) {
                    let (val, peak) = smoothed_core(core_idx, raw);
                    spans.extend(heatmap_cell_spans(
                        core_idx,
                        val,
                        peak,
                        cell_w,
                        col_idx + 1 < grid_cols,
                    ));
                }
            }
            lines.push(Line::from(spans));
        }
    } else {
        let bar_len = if two_cols {
            // Stretch across the full container width: 2 * ("C0  " [4] + bar + " 100%" [5]) + gap [2] = 20
            (inner_w.saturating_sub(20) / 2).clamp(4, 40)
        } else {
            inner_w.saturating_sub(11).clamp(6, 56)
        };

        if two_cols {
            let half = cores.len().div_ceil(2);
            for row_idx in 0..half {
                let mut spans = Vec::new();
                let (left_val, left_peak) = smoothed_core(row_idx, cores[row_idx]);
                spans.push(Span::styled(
                    format!("C{row_idx:<2} "),
                    Style::default().fg(palette().sage),
                ));
                spans.extend(core_bar_spans(left_val, left_peak, bar_len));
                spans.push(Span::styled(
                    format!("{left_val:>4.0}%  "),
                    Style::default().fg(level_color(left_val)),
                ));

                if let Some(&right_raw) = cores.get(row_idx + half) {
                    let right_idx = row_idx + half;
                    let (right_val, right_peak) = smoothed_core(right_idx, right_raw);
                    spans.push(Span::styled(
                        format!("C{right_idx:<2} "),
                        Style::default().fg(palette().sage),
                    ));
                    spans.extend(core_bar_spans(right_val, right_peak, bar_len));
                    spans.push(Span::styled(
                        format!("{right_val:>4.0}%"),
                        Style::default().fg(level_color(right_val)),
                    ));
                }
                lines.push(Line::from(spans));
            }
        } else {
            for (idx, &raw) in cores.iter().enumerate() {
                let (val, peak) = smoothed_core(idx, raw);
                let mut spans = vec![Span::styled(
                    format!("C{idx:<2} "),
                    Style::default().fg(palette().sage),
                )];
                spans.extend(core_bar_spans(val, peak, bar_len));
                spans.push(Span::styled(
                    format!(" {val:>4.0}%"),
                    Style::default().fg(level_color(val)),
                ));
                lines.push(Line::from(spans));
            }
        }
    }

    // Battery & power draw section
    if let Some(ref bat) = app.status.battery
        && lines.len() + 1 < inner_h
    {
        if lines.len() + 2 <= inner_h {
            lines.push(Line::raw(""));
        }
        let power = bat
            .power_watts
            .map(|w| format!(" · {w:.1}W"))
            .unwrap_or_default();
        let right_label = format!(" {:>3}% {}{}", bat.percent, bat.status, power);
        let bat_bar_len = inner_w
            .saturating_sub(4 + right_label.chars().count())
            .clamp(6, 42);
        let mut bat_spans = vec![Span::styled(
            "BAT ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )];
        bat_spans.extend(battery_bar_spans(bat.percent, bat_bar_len));
        bat_spans.push(Span::styled(
            format!(" {:>3}% ", bat.percent),
            Style::default()
                .fg(battery_color(bat.percent))
                .add_modifier(Modifier::BOLD),
        ));
        bat_spans.push(Span::styled(
            format!("{}{}", bat.status, power),
            Style::default().fg(palette().sage),
        ));
        lines.push(Line::from(bat_spans));

        // Battery health, cycle count & ETA row when space allows
        if lines.len() < inner_h {
            let mut meta = Vec::new();
            if let Some(health) = bat.health_percent {
                meta.push(format!("Health {health}%"));
            }
            if let Some(cycles) = bat.cycle_count {
                meta.push(format!("{cycles} cycles"));
            }
            if let Some(mins) = bat.time_remaining_mins {
                let verb = if bat.status.eq_ignore_ascii_case("charging") {
                    "to full"
                } else {
                    "left"
                };
                meta.push(format!("~{} {verb}", format_eta(mins)));
            }
            if !meta.is_empty() {
                lines.push(Line::from(vec![
                    Span::styled("PWR ", Style::default().fg(palette().sage)),
                    Span::styled(
                        truncate(&meta.join(" · "), inner_w.saturating_sub(4)),
                        Style::default().fg(palette().butter),
                    ),
                ]));
            }
        }
    }

    // Thermal sensors breakdown row when vertical space allows
    if !app.status.thermal_sensors.is_empty() && lines.len() < inner_h {
        if lines.len() + 2 < inner_h {
            lines.push(Line::raw(""));
        }
        let mut therm_spans = vec![Span::styled(
            "THM ",
            Style::default()
                .fg(palette().sage)
                .add_modifier(Modifier::BOLD),
        )];
        for (idx, sensor) in app.status.thermal_sensors.iter().enumerate() {
            if idx > 0 {
                therm_spans.push(Span::styled(" · ", Style::default().fg(palette().border)));
            }
            therm_spans.push(Span::styled(
                format!("{} ", sensor.label),
                Style::default().fg(palette().sage),
            ));
            therm_spans.push(Span::styled(
                format!("{:.0}°C", sensor.temp_celsius),
                Style::default()
                    .fg(temp_color(sensor.temp_celsius))
                    .add_modifier(Modifier::BOLD),
            ));
        }
        lines.push(Line::from(therm_spans));
    }

    // Scheduler / Clock boost summary row when vertical space allows
    if lines.len() < inner_h {
        let mut info_parts = Vec::new();
        if app.status.cpu_power.total_tasks > 0 {
            info_parts.push(format!(
                "{} run / {} thr",
                app.status.cpu_power.running_tasks, app.status.cpu_power.total_tasks
            ));
        }
        if let Some(max_mhz) = app.status.cpu_power.max_freq_mhz {
            info_parts.push(format!("Max {:.2} GHz", f64::from(max_mhz) / 1000.0));
        }
        info_parts.push(format!("Load {:.2}", app.status.load_average.one));

        lines.push(Line::from(vec![
            Span::styled("SYS ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&info_parts.join(" · "), inner_w.saturating_sub(4)),
                Style::default().fg(palette().sage),
            ),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

pub(super) fn draw_memory_and_storage(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let mem = &app.status.memory;
    let raw_used_pct = ratio_percent(mem.used_bytes, mem.total_bytes);
    let used_pct = app.disp_ram.clamp(0.0, 100.0);
    let cache_pct = ratio_percent(mem.cached_bytes, mem.total_bytes);
    let avail_pct = ratio_percent(mem.available_bytes, mem.total_bytes);

    let title_left = Line::from(vec![
        Span::styled(
            " ▸ MEMORY & STORAGE ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{} ", format_bytes(mem.total_bytes)),
            Style::default().fg(palette().sage),
        ),
    ]);

    let mem_accent = if matches!(
        app.bottleneck.kind,
        BottleneckKind::DiskIoStall | BottleneckKind::MemoryThrash | BottleneckKind::DStateFreeze
    ) || raw_used_pct >= 92.0
    {
        Some(palette().coral)
    } else if raw_used_pct >= 84.0 {
        Some(palette().amber)
    } else {
        None
    };

    let mut block = reactive_card_block(title_left, mem_accent, app.ui_phase);
    let mut psi_spans = Vec::new();
    if let Some(p) = app.status.cpu_pressure {
        psi_spans.push(Span::styled("C ", Style::default().fg(palette().sage)));
        psi_spans.push(Span::styled(
            format!("{:.0}%", p.some_avg10),
            Style::default()
                .fg(pressure_color(p.some_avg10))
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(p) = app.status.io_pressure {
        if !psi_spans.is_empty() {
            psi_spans.push(Span::styled("·", Style::default().fg(palette().border)));
        }
        psi_spans.push(Span::styled("IO ", Style::default().fg(palette().sage)));
        psi_spans.push(Span::styled(
            format!("{:.0}%", p.some_avg10),
            Style::default()
                .fg(pressure_color(p.some_avg10))
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(p) = app.status.memory_pressure {
        if !psi_spans.is_empty() {
            psi_spans.push(Span::styled("·", Style::default().fg(palette().border)));
        }
        psi_spans.push(Span::styled("M ", Style::default().fg(palette().sage)));
        psi_spans.push(Span::styled(
            format!("{:.0}%", p.some_avg10),
            Style::default()
                .fg(pressure_color(p.some_avg10))
                .add_modifier(Modifier::BOLD),
        ));
    }
    if app.status.uninterruptible_count > 0 {
        psi_spans.push(Span::styled(
            format!(" D:{}", app.status.uninterruptible_count),
            Style::default()
                .fg(palette().coral)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if !psi_spans.is_empty() {
        psi_spans.insert(
            0,
            Span::styled(" PSI ", Style::default().fg(palette().sage)),
        );
        psi_spans.push(Span::raw(" "));
        block = block.title_top(Line::from(psi_spans).alignment(Alignment::Right));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let inner_w = usize::from(inner.width);
    let inner_h = usize::from(inner.height);
    let label_w: usize = if inner_w >= 58 {
        10
    } else if inner_w >= 46 {
        8
    } else {
        6
    };
    // Dynamic full-width bar: label_w + bar_w + " 100.0% " (8) + "330.2 GiB free" (15)
    let bar_w = inner_w.saturating_sub(label_w + 23).clamp(8, 56);
    let mut lines = Vec::new();

    // RAM Used
    let mut used_row = vec![Span::styled(
        format!("{:<label_w$}", "USED"),
        Style::default()
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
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
        Style::default().fg(palette().butter),
    ));
    lines.push(Line::from(used_row));

    // RAM Cached
    let mut cache_row = vec![Span::styled(
        format!("{:<label_w$}", "CACHE"),
        Style::default().fg(palette().sage),
    )];
    cache_row.extend(colored_bar_spans(cache_pct, bar_w, palette().mint));
    cache_row.push(Span::styled(
        format!(" {:>4.1}% ", cache_pct),
        Style::default().fg(palette().mint),
    ));
    cache_row.push(Span::styled(
        format_bytes(mem.cached_bytes),
        Style::default().fg(palette().sage),
    ));
    lines.push(Line::from(cache_row));

    // RAM Available
    let mut avail_row = vec![Span::styled(
        format!("{:<label_w$}", "AVAIL"),
        Style::default().fg(palette().sage),
    )];
    avail_row.extend(colored_bar_spans(avail_pct, bar_w, palette().butter));
    avail_row.push(Span::styled(
        format!(" {:>4.1}% ", avail_pct),
        Style::default().fg(palette().butter),
    ));
    avail_row.push(Span::styled(
        format_bytes(mem.available_bytes),
        Style::default().fg(palette().sage),
    ));
    lines.push(Line::from(avail_row));

    let storage_rows = usize::from(mem.swap_total_bytes > 0) + app.status.disks.len();
    let extra_rows =
        usize::from(app.status.zram.is_some()) + usize::from(app.status.disk_io.is_some());
    let min_for_trend = 3 + storage_rows + extra_rows + 3; // data rows + 3 rows reserved for RAM TREND
    if inner_h > min_for_trend {
        lines.push(Line::raw(""));
    }

    if mem.swap_total_bytes > 0 {
        let swap_pct = app.disp_swap.clamp(0.0, 100.0);
        let mut s = vec![Span::styled(
            format!("{:<label_w$}", "SWAP"),
            Style::default().fg(palette().sage),
        )];
        s.extend(mini_bar_spans(swap_pct, bar_w));
        s.push(Span::styled(
            format!(" {:>4.1}% ", swap_pct),
            Style::default().fg(level_color(swap_pct)),
        ));
        s.push(Span::styled(
            format_bytes(mem.swap_used_bytes),
            Style::default().fg(palette().sage),
        ));
        lines.push(Line::from(s));
        if !app.status.disks.is_empty() && inner_h > min_for_trend + 1 {
            lines.push(Line::raw(""));
        }
    }

    let mount_max = label_w.saturating_sub(1).max(5);
    for disk in &app.status.disks {
        let used = disk.total_bytes.saturating_sub(disk.available_bytes);
        let pct = ratio_percent(used, disk.total_bytes);
        let mount = truncate(&disk.mount_point, mount_max);
        let mut d = vec![Span::styled(
            format!("{mount:<label_w$}"),
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )];
        d.extend(mini_bar_spans(pct, bar_w));
        d.push(Span::styled(
            format!(" {:>4.1}% ", pct),
            Style::default().fg(level_color(pct)),
        ));
        d.push(Span::styled(
            format!("{} free", format_bytes(disk.available_bytes)),
            Style::default().fg(palette().sage),
        ));
        lines.push(Line::from(d));
    }

    // ZRAM compression efficiency row
    if let Some(zram) = app.status.zram
        && lines.len() < inner_h
    {
        if inner_h > min_for_trend + 2 {
            lines.push(Line::raw(""));
        }
        let saved = zram.orig_bytes.saturating_sub(zram.compr_bytes);
        lines.push(Line::from(vec![
            Span::styled(
                format!("{:<label_w$}", "ZRAM"),
                Style::default().fg(palette().sage),
            ),
            Span::styled(
                format!(
                    "{} → {} ",
                    format_bytes(zram.orig_bytes),
                    format_bytes(zram.compr_bytes)
                ),
                Style::default().fg(palette().butter),
            ),
            Span::styled(
                format!("({:.1}x · saved {})", zram.ratio, format_bytes(saved)),
                Style::default().fg(palette().mint),
            ),
        ]));
    }

    // Live Disk I/O throughput row
    if let Some(ref io) = app.status.disk_io
        && lines.len() < inner_h
    {
        let mut spans = vec![
            Span::styled(
                format!("{:<label_w$}", "DISK IO"),
                Style::default().fg(palette().sage),
            ),
            Span::styled(
                format!("{} ", io.device),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("R ", Style::default().fg(palette().sage)),
            Span::styled(
                format_rate(io.read_bytes_per_sec),
                Style::default()
                    .fg(palette().mint)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  W ", Style::default().fg(palette().sage)),
            Span::styled(
                format_rate(io.write_bytes_per_sec),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        if inner_w >= 58 {
            spans.push(Span::styled(
                format!(
                    "  (tot R {} / W {})",
                    format_bytes(io.total_read_bytes),
                    format_bytes(io.total_write_bytes)
                ),
                Style::default().fg(palette().sage),
            ));
        }
        lines.push(Line::from(spans));
    }

    let top_rows = lines.len().min(inner_h) as u16;
    let remaining_h = inner.height.saturating_sub(top_rows);

    if remaining_h >= 2 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(top_rows),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(inner);

        frame.render_widget(Paragraph::new(lines), chunks[0]);

        let peak_ram = app.ram_history.iter().copied().fold(used_pct, f64::max);
        let header_line = format!("─ RAM TREND · peak {peak_ram:.1}% ");
        let fill_len = inner_w.saturating_sub(header_line.chars().count());
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(header_line, Style::default().fg(palette().sage)),
                Span::styled("─".repeat(fill_len), Style::default().fg(palette().forest)),
            ])),
            chunks[1],
        );

        let samples: Vec<f64> = app.ram_history.iter().copied().collect();
        let max_x = (HISTORY_CAP.saturating_sub(1)) as f64;
        let offset = HISTORY_CAP.saturating_sub(samples.len()) as f64;
        let ram_canvas = Canvas::default()
            .background_color(palette().canvas)
            .marker(Marker::Braille)
            .x_bounds([0.0, max_x])
            .y_bounds([0.0, 100.0])
            .paint(move |ctx| {
                ctx.draw(&CanvasLine {
                    x1: 0.0,
                    y1: 50.0,
                    x2: max_x,
                    y2: 50.0,
                    color: palette().forest,
                });
                let mut calm_pts = Vec::new();
                let mut warm_pts = Vec::new();
                let mut hot_pts = Vec::new();
                for (i, &val) in samples.iter().enumerate() {
                    let x = offset + i as f64;
                    let steps = ((val / 10.0).ceil() as usize).max(1);
                    for s in 0..=steps {
                        let y = (val * (s as f64 / steps as f64)).clamp(1.0, 100.0);
                        if val >= 85.0 {
                            hot_pts.push((x, y));
                        } else if val >= 68.0 {
                            warm_pts.push((x, y));
                        } else {
                            calm_pts.push((x, y));
                        }
                    }
                }
                if !calm_pts.is_empty() {
                    ctx.draw(&Points {
                        coords: &calm_pts,
                        color: palette().mint,
                    });
                }
                if !warm_pts.is_empty() {
                    ctx.draw(&Points {
                        coords: &warm_pts,
                        color: palette().butter,
                    });
                }
                if !hot_pts.is_empty() {
                    ctx.draw(&Points {
                        coords: &hot_pts,
                        color: palette().coral,
                    });
                }
            });
        frame.render_widget(ram_canvas, chunks[2]);
    } else {
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

pub(super) fn draw_dev_environment(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let title_left = Line::from(vec![Span::styled(
        " ▸ DEV ENVIRONMENT ",
        Style::default()
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )]);
    let dev_accent = (!app.status.failed_user_units.is_empty()).then_some(palette().amber);
    let mut block = reactive_card_block(title_left, dev_accent, app.ui_phase);
    if let Some(ref net) = app.status.net_traffic {
        block = block.title_top(
            Line::from(vec![
                Span::styled(" ↓ ", Style::default().fg(palette().mint)),
                Span::styled(
                    format_rate(net.rx_bytes_per_sec),
                    Style::default()
                        .fg(palette().mint)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  ↑ ", Style::default().fg(palette().butter)),
                Span::styled(
                    format!("{} ", format_rate(net.tx_bytes_per_sec)),
                    Style::default()
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                ),
            ])
            .alignment(Alignment::Right),
        );
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let inner_w = usize::from(inner.width);
    let inner_h = usize::from(inner.height);
    let max_val = inner_w.saturating_sub(10).max(8);
    let mut lines = Vec::new();

    // Network interface + live throughput + sparkline
    let net_str = app
        .status
        .network
        .as_ref()
        .map(|n| format!("{} · {}", n.interface, n.ipv4))
        .unwrap_or_else(|| String::from("offline / local"));
    let mut net_spans = vec![
        Span::styled("NET       ", Style::default().fg(palette().sage)),
        Span::styled(
            truncate(&net_str, max_val),
            Style::default().fg(palette().mint),
        ),
    ];
    if let Some(ref traffic) = app.status.net_traffic
        && inner_w >= 54
    {
        net_spans.push(Span::styled(
            format!(
                "  (tot ↓{} ↑{})",
                format_bytes(traffic.total_rx_bytes),
                format_bytes(traffic.total_tx_bytes)
            ),
            Style::default().fg(palette().sage),
        ));
    }
    lines.push(Line::from(net_spans));

    if let Some(ref traffic) = app.status.net_traffic
        && lines.len() + 4 < inner_h
    {
        let spark_w = (inner_w.saturating_sub(34) / 2).clamp(5, 16);
        let rx_spark = sparkline_string(&app.net_history, spark_w);
        let tx_spark = sparkline_string(&app.net_tx_history, spark_w);
        lines.push(Line::from(vec![
            Span::styled("TRAFFIC   ", Style::default().fg(palette().sage)),
            Span::styled(
                format!("↓{:<9}", format_rate(traffic.rx_bytes_per_sec)),
                Style::default().fg(palette().mint),
            ),
            Span::styled(rx_spark, Style::default().fg(palette().mint)),
            Span::styled(
                format!(" ↑{:<9}", format_rate(traffic.tx_bytes_per_sec)),
                Style::default().fg(palette().butter),
            ),
            Span::styled(tx_spark, Style::default().fg(palette().butter)),
        ]));
    }

    // Listening Ports — prioritize user-owned & dev ports (e.g. :8080, :3000) first so active
    // localhost servers are always visible even when many system sockets are open.
    let per_row = if inner_w >= 58 { 3 } else { 2 };
    let max_port_rows = if inner_h >= 12 { 4 } else { 3 };
    let ordered_ports = prioritized_ports(&app.status.listening_ports);
    if ordered_ports.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("PORTS     ", Style::default().fg(palette().sage)),
            Span::styled("none listening", Style::default().fg(palette().sage)),
        ]));
    } else {
        let total_ports = ordered_ports.len();
        let max_shown = per_row * max_port_rows;
        let overflow = total_ports.saturating_sub(max_shown);
        let port_label_padded = format!("{:<10}", format!("PORTS {total_ports}"));

        let chunks: Vec<&[&ListeningPort]> =
            ordered_ports.chunks(per_row).take(max_port_rows).collect();
        let last_row_idx = chunks.len().saturating_sub(1);

        for (row_i, chunk) in chunks.into_iter().enumerate() {
            let mut spans = vec![Span::styled(
                if row_i == 0 {
                    port_label_padded.clone()
                } else {
                    String::from("          ")
                },
                Style::default().fg(palette().sage),
            )];
            for (idx, p) in chunk.iter().enumerate() {
                if idx > 0 {
                    spans.push(Span::styled(" · ", Style::default().fg(palette().border)));
                }
                let proc_name = p
                    .process
                    .as_deref()
                    .unwrap_or_else(|| well_known_port_label(p.port));
                let is_dev = is_user_or_dev_port(p);
                if is_dev {
                    spans.push(Span::styled("●", Style::default().fg(palette().mint)));
                }
                spans.push(Span::styled(
                    format!(":{}", p.port),
                    Style::default()
                        .fg(if is_dev {
                            palette().butter
                        } else {
                            palette().sage
                        })
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    format!(" {}", truncate(proc_name, 10)),
                    Style::default().fg(if is_dev {
                        palette().mint
                    } else {
                        palette().sage
                    }),
                ));
            }
            if row_i == last_row_idx && overflow > 0 {
                spans.push(Span::styled(
                    format!(" +{overflow} more"),
                    Style::default()
                        .fg(palette().amber)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            lines.push(Line::from(spans));
        }
    }

    // Podman / Toolbox Containers
    if app.status.containers.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("PODMAN    ", Style::default().fg(palette().sage)),
            Span::styled(
                "0 running (podman / docker)",
                Style::default().fg(palette().sage),
            ),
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
            Span::styled("PODMAN    ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&summary, max_val),
                Style::default().fg(palette().butter),
            ),
        ]));
    }

    // Systemd user health
    if app.status.failed_user_units.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("SYSTEMD   ", Style::default().fg(palette().sage)),
            Span::styled(
                "✓ all user units healthy",
                Style::default().fg(palette().mint),
            ),
        ]));
    } else {
        let failed = format!(
            "▲ {} failed: {}",
            app.status.failed_user_units.len(),
            app.status.failed_user_units.join(", ")
        );
        lines.push(Line::from(vec![
            Span::styled("SYSTEMD   ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&failed, max_val),
                Style::default().fg(palette().amber),
            ),
        ]));
    }

    // Detected developer toolchains strip
    if !app.status.toolchains.is_empty() && lines.len() < inner_h {
        if lines.len() + 3 < inner_h {
            lines.push(Line::raw(""));
        }
        let stack_summary = app
            .status
            .toolchains
            .iter()
            .map(|t| format!("{} {}", t.name, t.version))
            .collect::<Vec<_>>()
            .join(" · ");
        lines.push(Line::from(vec![
            Span::styled("STACK     ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&stack_summary, max_val),
                Style::default().fg(palette().butter),
            ),
        ]));
    }

    // Workspace projects quick summary
    if app.projects_loaded && lines.len() < inner_h {
        let dirty = app
            .projects
            .iter()
            .filter(|p| p.git_dirty_count > 0)
            .count();
        let summary = if app.projects.is_empty() {
            String::from("0 repos · press [3] to view")
        } else if dirty > 0 {
            format!(
                "{} repo(s) · {} dirty · press [3] or [e]",
                app.projects.len(),
                dirty
            )
        } else {
            format!(
                "{} repo(s) · all clean · press [3] or [e]",
                app.projects.len()
            )
        };
        lines.push(Line::from(vec![
            Span::styled("PROJECTS  ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&summary, max_val),
                Style::default().fg(if dirty > 0 {
                    palette().amber
                } else {
                    palette().mint
                }),
            ),
        ]));
    }

    // Cremlyn SQLite history & background timer status
    if lines.len() < inner_h {
        lines.push(Line::from(vec![
            Span::styled("HISTORY   ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&app.observatory_summary, max_val),
                Style::default().fg(palette().sage),
            ),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

pub(super) fn draw_gpu(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let Some(gpu) = app.gpus.get(app.gpu_idx) else {
        let block = card_block(Line::from(Span::styled(
            " ▸ GPU MONITOR ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "  No DRM or NVIDIA GPU telemetry exposed in /sys/class/drm.",
                    Style::default().fg(palette().sage),
                )),
            ])
            .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    };

    let sections = if area.height >= 20 {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage(34),
                Constraint::Length(10),
                Constraint::Min(5),
            ])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(4),
                Constraint::Length(5),
                Constraint::Min(3),
            ])
            .split(area)
    };

    // 1. Live GPU Activity Braille Waveform
    let busy_val = app.disp_gpu.clamp(0.0, 100.0);

    let clock_str = match (gpu.cur_freq_mhz, gpu.max_freq_mhz) {
        (Some(cur), Some(max)) => format!(" · {cur}/{max} MHz"),
        (Some(cur), None) => format!(" · {cur} MHz"),
        _ => String::new(),
    };
    let wave_left = Line::from(vec![
        Span::styled(
            " ▸ GPU WAVEFORM ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{busy_val:>4.1}%"),
            Style::default()
                .fg(level_color(busy_val))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("{clock_str} "), Style::default().fg(palette().mint)),
    ]);

    let state_label = gpu.runtime_status.as_deref().unwrap_or("ready");
    let switch_hint = if app.gpus.len() > 1 {
        format!(" [{}/{} ←/→]", app.gpu_idx + 1, app.gpus.len())
    } else {
        String::new()
    };
    let wave_right = Line::from(Span::styled(
        format!(
            " {} ({}) · {state_label}{switch_hint} ",
            gpu.vendor, gpu.driver
        ),
        Style::default().fg(palette().sage),
    ));

    let gpu_accent =
        if !gpu.throttle_reasons.is_empty() || gpu.temp_celsius.is_some_and(|t| t >= 88.0) {
            Some(palette().coral)
        } else if gpu.temp_celsius.is_some_and(|t| t >= 78.0) {
            Some(palette().amber)
        } else {
            None
        };

    let wave_block = reactive_card_block(wave_left, gpu_accent, app.ui_phase)
        .title_top(wave_right.alignment(Alignment::Right));
    let samples: Vec<f64> = app.gpu_history.iter().copied().collect();
    let max_x = (HISTORY_CAP.saturating_sub(1)) as f64;
    let offset = HISTORY_CAP.saturating_sub(samples.len()) as f64;

    let canvas = Canvas::default()
        .block(wave_block)
        .background_color(palette().canvas)
        .marker(Marker::Braille)
        .x_bounds([0.0, max_x])
        .y_bounds([0.0, 100.0])
        .paint(move |ctx| {
            ctx.draw(&CanvasLine {
                x1: 0.0,
                y1: 50.0,
                x2: max_x,
                y2: 50.0,
                color: palette().forest,
            });
            let mut calm_pts = Vec::new();
            let mut warm_pts = Vec::new();
            let mut hot_pts = Vec::new();

            for (i, &val) in samples.iter().enumerate() {
                let x = offset + i as f64;
                let steps = ((val / 8.0).ceil() as usize).max(1);
                for s in 0..=steps {
                    let y = (val * (s as f64 / steps as f64)).clamp(1.0, 100.0);
                    if val >= 85.0 {
                        hot_pts.push((x, y));
                    } else if val >= 60.0 {
                        warm_pts.push((x, y));
                    } else {
                        calm_pts.push((x, y));
                    }
                }
            }
            if !calm_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &calm_pts,
                    color: palette().mint,
                });
            }
            if !warm_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &warm_pts,
                    color: palette().butter,
                });
            }
            if !hot_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &hot_pts,
                    color: palette().coral,
                });
            }
        });
    frame.render_widget(canvas, sections[0]);

    // 2. GPU Hardware, Clocks, VRAM/Shared, Throttle & Displays
    let hw_title = Line::from(vec![
        Span::styled(
            " ▸ GPU TELEMETRY ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{} ", gpu.card_id),
            Style::default().fg(palette().sage),
        ),
    ]);
    let mut hw_block = card_block(hw_title);
    if let Some(ref slot) = gpu.pci_slot {
        hw_block = hw_block.title_top(
            Line::from(Span::styled(
                format!(" PCI {slot} "),
                Style::default().fg(palette().sage),
            ))
            .alignment(Alignment::Right),
        );
    }
    let hw_inner = hw_block.inner(sections[1]);
    frame.render_widget(hw_block, sections[1]);

    let hw_w = usize::from(hw_inner.width);
    let max_val = hw_w.saturating_sub(11).max(12);
    let bar_w = hw_w.saturating_sub(34).clamp(8, 44);
    let mut hw_lines = Vec::new();

    hw_lines.push(Line::from(vec![
        Span::styled("MODEL     ", Style::default().fg(palette().sage)),
        Span::styled(
            truncate(&gpu.name, max_val),
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
    ]));

    // Busy bar
    let mut busy_row = vec![Span::styled(
        "BUSY      ",
        Style::default().fg(palette().sage),
    )];
    busy_row.extend(mini_bar_spans(busy_val, bar_w));
    let busy_src = if gpu.busy_percent.is_some() {
        "RC6 / hardware"
    } else {
        "clock estimate"
    };
    busy_row.push(Span::styled(
        format!(" {:>5.1}% ", busy_val),
        Style::default()
            .fg(level_color(busy_val))
            .add_modifier(Modifier::BOLD),
    ));
    busy_row.push(Span::styled(busy_src, Style::default().fg(palette().sage)));
    hw_lines.push(Line::from(busy_row));

    // Clock bar
    if let (Some(cur), Some(max)) = (gpu.cur_freq_mhz, gpu.max_freq_mhz) {
        let clk_pct = if max > 0 {
            (f64::from(cur) / f64::from(max)) * 100.0
        } else {
            0.0
        };
        let mut clk_row = vec![Span::styled(
            "CLOCK     ",
            Style::default().fg(palette().sage),
        )];
        clk_row.extend(colored_bar_spans(clk_pct, bar_w, palette().mint));
        let req = gpu
            .req_freq_mhz
            .map(|r| format!(" (req {r})"))
            .unwrap_or_default();
        clk_row.push(Span::styled(
            format!(" {cur:>4} / {max} MHz"),
            Style::default().fg(palette().butter),
        ));
        clk_row.push(Span::styled(req, Style::default().fg(palette().sage)));
        hw_lines.push(Line::from(clk_row));
    }

    // VRAM (discrete) or Shared Memory (integrated)
    if let (Some(used), Some(total)) = (gpu.vram_used_bytes, gpu.vram_total_bytes) {
        let vram_pct = ratio_percent(used, total);
        let mut vr = vec![Span::styled(
            "VRAM      ",
            Style::default().fg(palette().sage),
        )];
        vr.extend(mini_bar_spans(vram_pct, bar_w));
        vr.push(Span::styled(
            format!(" {:>4.1}% ", vram_pct),
            Style::default().fg(level_color(vram_pct)),
        ));
        vr.push(Span::styled(
            format!("{} / {}", format_bytes(used), format_bytes(total)),
            Style::default().fg(palette().butter),
        ));
        hw_lines.push(Line::from(vr));
    } else {
        hw_lines.push(Line::from(vec![
            Span::styled("MEMORY    ", Style::default().fg(palette().sage)),
            Span::styled("Shared System RAM", Style::default().fg(palette().butter)),
            Span::styled(
                format!(
                    " (Integrated iGPU · {} host RAM available)",
                    format_bytes(app.status.memory.available_bytes)
                ),
                Style::default().fg(palette().sage),
            ),
        ]));
    }

    // Thermals, Power & Throttle status
    let mut stat_spans = vec![Span::styled(
        "STATUS    ",
        Style::default().fg(palette().sage),
    )];
    if gpu.throttle_reasons.is_empty() {
        stat_spans.push(Span::styled(
            "✓ no throttling",
            Style::default().fg(palette().mint),
        ));
    } else {
        stat_spans.push(Span::styled(
            format!("▲ throttled: {}", gpu.throttle_reasons.join(", ")),
            Style::default()
                .fg(palette().coral)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(t) = gpu.temp_celsius {
        stat_spans.push(Span::styled(" · ", Style::default().fg(palette().border)));
        stat_spans.push(Span::styled(
            format!("{t:.0}°C"),
            Style::default()
                .fg(temp_color(t))
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(w) = gpu.power_watts {
        stat_spans.push(Span::styled(
            format!(" · {w:.1}W"),
            Style::default().fg(palette().butter),
        ));
    }
    hw_lines.push(Line::from(stat_spans));

    // Hardware Engines
    if !gpu.engines.is_empty() {
        hw_lines.push(Line::from(vec![
            Span::styled("ENGINES   ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&gpu.engines.join(" · "), max_val),
                Style::default().fg(palette().mint),
            ),
        ]));
    }

    // Displays
    if !gpu.displays.is_empty() {
        let connected: Vec<String> = gpu
            .displays
            .iter()
            .filter(|d| d.connected)
            .map(|d| match &d.mode {
                Some(m) => format!("● {} ({m})", d.connector),
                None => format!("● {}", d.connector),
            })
            .collect();
        let disconn = gpu.displays.iter().filter(|d| !d.connected).count();
        let mut disp_text = if connected.is_empty() {
            String::from("no active display")
        } else {
            connected.join(" · ")
        };
        if disconn > 0 {
            disp_text.push_str(&format!(" · {disconn} disconnected"));
        }
        hw_lines.push(Line::from(vec![
            Span::styled("DISPLAYS  ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&disp_text, max_val),
                Style::default().fg(palette().butter),
            ),
        ]));
    }

    frame.render_widget(Paragraph::new(hw_lines), hw_inner);

    // 3. Active GPU Clients Table (from /proc/<pid>/fdinfo)
    let proc_title = Line::from(vec![
        Span::styled(
            " ▸ GPU CLIENTS ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("({} active) ", gpu.processes.len()),
            Style::default().fg(palette().sage),
        ),
    ]);
    let proc_block = card_block(proc_title);

    if gpu.processes.is_empty() {
        let p_inner = proc_block.inner(sections[2]);
        frame.render_widget(proc_block, sections[2]);
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "  No user DRM render clients currently active (apps like Brave, GNOME Shell, or games appear here).",
                    Style::default().fg(palette().sage),
                )),
            ])
            .wrap(Wrap { trim: true }),
            p_inner,
        );
    } else {
        let rows: Vec<Row<'_>> = gpu
            .processes
            .iter()
            .map(|p| {
                let mem = if p.memory_bytes > 0 {
                    format_bytes(p.memory_bytes)
                } else {
                    String::from("shared")
                };
                let render = if p.render_ns > 0 {
                    format_duration_ns(p.render_ns)
                } else {
                    String::from("—")
                };
                Row::new(vec![
                    Cell::from(format!("{:>6}", p.pid)).style(Style::default().fg(palette().sage)),
                    Cell::from(truncate(&p.name, 26)).style(
                        Style::default()
                            .fg(palette().butter)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Cell::from(format!("{mem:>10}")).style(Style::default().fg(palette().mint)),
                    Cell::from(format!("{render:>10}")).style(Style::default().fg(palette().sage)),
                ])
            })
            .collect();

        let header = Row::new(vec![
            Cell::from("   PID"),
            Cell::from("CLIENT PROCESS"),
            Cell::from("   GPU MEM"),
            Cell::from("    RENDER"),
        ])
        .style(
            Style::default()
                .fg(palette().sage)
                .add_modifier(Modifier::BOLD),
        );

        let table = Table::new(
            rows,
            [
                Constraint::Length(7),
                Constraint::Min(16),
                Constraint::Length(11),
                Constraint::Length(11),
            ],
        )
        .header(header)
        .block(proc_block);

        frame.render_widget(table, sections[2]);
    }
}

/// Core utilization gauge (`mini_bar_spans`) with a decaying Butter peak-hold tick (`│`) in trailing headroom.
pub(super) fn core_bar_spans(percent: f64, peak_percent: f64, width: usize) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let clamped = percent.clamp(0.0, 100.0);
    let peak = peak_percent.clamp(clamped, 100.0);
    if peak - clamped <= 3.0 {
        return mini_bar_spans(clamped, width);
    }

    let lit = ((clamped / 100.0) * width as f64).round() as usize;
    let lit = if clamped > 0.5 { lit.max(1) } else { 0 }.min(width);
    let peak_idx = (((peak / 100.0) * width as f64).round() as usize)
        .saturating_sub(1)
        .min(width.saturating_sub(1));

    if peak_idx < lit || width.saturating_sub(lit) == 0 {
        return mini_bar_spans(clamped, width);
    }

    let mut spans = Vec::with_capacity(6);
    if lit > 0 {
        // Reuse the filled portion + needle from `mini_bar_spans`, stripping its trailing empty run.
        let mut base = mini_bar_spans(clamped, width);
        if width > lit {
            base.pop();
        }
        spans.extend(base);
    }

    let before_peak = peak_idx.saturating_sub(lit);
    let after_peak = width.saturating_sub(peak_idx + 1);
    if before_peak > 0 {
        spans.push(Span::styled(
            "┄".repeat(before_peak),
            Style::default().fg(palette().forest),
        ));
    }
    spans.push(Span::styled(
        "│",
        Style::default()
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    ));
    if after_peak > 0 {
        spans.push(Span::styled(
            "┄".repeat(after_peak),
            Style::default().fg(palette().forest),
        ));
    }
    spans
}

fn heatmap_cell_spans(
    core_idx: usize,
    percent: f64,
    peak_percent: f64,
    cell_width: usize,
    pad_right: bool,
) -> Vec<Span<'static>> {
    let val = percent.clamp(0.0, 100.0);
    let glyph = if peak_percent - val >= 14.0 && val < 70.0 {
        "◈"
    } else if val >= 85.0 {
        "█"
    } else if val >= 60.0 {
        "▓"
    } else if val >= 30.0 {
        "▒"
    } else if val >= 5.0 {
        "░"
    } else {
        "·"
    };
    let glyph_color = if glyph == "◈" {
        palette().butter
    } else {
        level_color(val)
    };
    let label = format!("C{core_idx:<2}");
    let pct = format!("{val:>3.0}%");
    let used = label.len() + 1 + pct.len();
    let tail = if pad_right {
        cell_width.saturating_sub(used).max(1)
    } else {
        0
    };
    let mut spans = vec![
        Span::styled(label, Style::default().fg(palette().sage)),
        Span::styled(
            glyph,
            Style::default()
                .fg(glyph_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(pct, Style::default().fg(level_color(val))),
    ];
    if tail > 0 {
        spans.push(Span::raw(" ".repeat(tail)));
    }
    spans
}

/// Signature Cremlyn gradient telemetry meter (`▰▰▰▰◆┄┄┄┄`) with Mint -> Butter -> Amber -> Coral ramp.
fn mini_bar_spans(percent: f64, width: usize) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let clamped = percent.clamp(0.0, 100.0);
    let lit = ((clamped / 100.0) * width as f64).round() as usize;
    let lit = if clamped > 0.5 { lit.max(1) } else { 0 }.min(width);
    let empty = width.saturating_sub(lit);

    if lit == 0 {
        return vec![Span::styled(
            "┄".repeat(width),
            Style::default().fg(palette().forest),
        )];
    }

    let body_count = lit.saturating_sub(1);
    let mut spans = Vec::with_capacity(5);
    let mut run_color: Option<Color> = None;
    let mut run_len = 0usize;

    for i in 0..body_count {
        let pos_pct = ((i + 1) as f64 / width as f64) * 100.0;
        let seg_color = if pos_pct >= 85.0 {
            palette().coral
        } else if pos_pct >= 65.0 {
            palette().amber
        } else if pos_pct >= 35.0 {
            palette().butter
        } else {
            palette().mint
        };
        if run_color == Some(seg_color) {
            run_len += 1;
        } else {
            if let Some(c) = run_color {
                spans.push(Span::styled("▰".repeat(run_len), Style::default().fg(c)));
            }
            run_color = Some(seg_color);
            run_len = 1;
        }
    }
    if let Some(c) = run_color {
        spans.push(Span::styled("▰".repeat(run_len), Style::default().fg(c)));
    }

    // Cremlyn's signature diamond needle tip at the live reading position.
    let tip_color = if clamped >= 85.0 {
        palette().coral
    } else if clamped >= 65.0 {
        palette().amber
    } else {
        palette().butter
    };
    spans.push(Span::styled(
        "◆",
        Style::default().fg(tip_color).add_modifier(Modifier::BOLD),
    ));
    if empty > 0 {
        spans.push(Span::styled(
            "┄".repeat(empty),
            Style::default().fg(palette().forest),
        ));
    }
    spans
}

/// Single-accent Cremlyn telemetry meter (`▰▰▰▰◆┄┄┄┄`) for dedicated categories (Cache, Avail, Clock, Battery).
fn colored_bar_spans(percent: f64, width: usize, color: Color) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let clamped = percent.clamp(0.0, 100.0);
    let lit = ((clamped / 100.0) * width as f64).round() as usize;
    let lit = if clamped > 0.5 { lit.max(1) } else { 0 }.min(width);
    let empty = width.saturating_sub(lit);

    if lit == 0 {
        return vec![Span::styled(
            "┄".repeat(width),
            Style::default().fg(palette().forest),
        )];
    }

    let body = "▰".repeat(lit.saturating_sub(1));
    let mut spans = Vec::with_capacity(3);
    if !body.is_empty() {
        spans.push(Span::styled(body, Style::default().fg(color)));
    }
    spans.push(Span::styled(
        "◆",
        Style::default()
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    ));
    if empty > 0 {
        spans.push(Span::styled(
            "┄".repeat(empty),
            Style::default().fg(palette().forest),
        ));
    }
    spans
}

fn battery_bar_spans(percent: u8, width: usize) -> Vec<Span<'static>> {
    colored_bar_spans(f64::from(percent.min(100)), width, battery_color(percent))
}

pub(super) fn share_bar_string(percent: f64) -> String {
    const SLOTS: usize = 8;
    let scaled = ((percent / 35.0).clamp(0.0, 1.0) * SLOTS as f64).round() as usize;
    let lit = if percent > 0.2 { scaled.max(1) } else { 0 }.min(SLOTS);
    format!("{}{}", "▪".repeat(lit), "·".repeat(SLOTS - lit))
}

pub(super) fn level_color(percent: f64) -> Color {
    if percent >= 85.0 {
        palette().coral
    } else if percent >= 65.0 {
        palette().amber
    } else {
        palette().butter
    }
}

fn temp_color(temp_c: f32) -> Color {
    if temp_c >= 80.0 {
        palette().coral
    } else if temp_c >= 65.0 {
        palette().amber
    } else {
        palette().mint
    }
}

fn pressure_color(avg10: f32) -> Color {
    if avg10 >= 20.0 {
        palette().coral
    } else if avg10 >= 5.0 {
        palette().amber
    } else {
        palette().mint
    }
}

pub(super) fn format_rate(bytes_per_sec: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let b = bytes_per_sec as f64;
    if b >= MIB {
        format!("{:.1} MiB/s", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KiB/s", b / KIB)
    } else {
        format!("{bytes_per_sec} B/s")
    }
}

fn format_eta(mins: u32) -> String {
    let h = mins / 60;
    let m = mins % 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{m}m")
    }
}

fn sparkline_string(samples: &VecDeque<u64>, width: usize) -> String {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if width == 0 {
        return String::new();
    }
    let slice: Vec<u64> = if samples.len() > width {
        samples
            .iter()
            .skip(samples.len() - width)
            .copied()
            .collect()
    } else {
        samples.iter().copied().collect()
    };
    let peak = slice.iter().copied().max().unwrap_or(0).max(1);
    let pad = width.saturating_sub(slice.len());
    let mut out = "▁".repeat(pad);
    for val in slice {
        let idx = (((val as f64 / peak as f64) * 7.0).round() as usize).min(7);
        out.push(BLOCKS[idx]);
    }
    out
}

fn battery_color(percent: u8) -> Color {
    if percent <= 20 {
        palette().coral
    } else if percent <= 40 {
        palette().amber
    } else {
        palette().mint
    }
}

pub(super) fn ratio_percent(part: u64, total: u64) -> f64 {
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
