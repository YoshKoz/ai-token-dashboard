use ratatui::{
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap},
    Frame,
};

use crate::model::{fmt_tokens, progress_bar, AppInfo, AppStatus, Confidence};
use chrono::{Local, Utc};

use super::App;

const BAR_WIDTH: usize = 10;

pub struct ColorTheme {
    pub name: &'static str,
    pub highlight_bg: Color,
    pub dim: Color,
    pub dim_selected: Color,
    pub border: Color,
    pub separator: Color,
}

impl ColorTheme {
    pub const ALL: &'static [ColorTheme] = &[
        ColorTheme {
            name: "OLED",
            highlight_bg: Color::Rgb(0, 95, 140),
            dim: Color::Rgb(165, 190, 215),
            dim_selected: Color::Rgb(230, 242, 255),
            border: Color::Rgb(0, 130, 165),
            separator: Color::Rgb(70, 95, 125),
        },
        ColorTheme {
            name: "Ocean",
            highlight_bg: Color::Rgb(0, 75, 170),
            dim: Color::Rgb(145, 190, 235),
            dim_selected: Color::Rgb(210, 235, 255),
            border: Color::Rgb(60, 130, 200),
            separator: Color::Rgb(45, 80, 130),
        },
        ColorTheme {
            name: "Violet",
            highlight_bg: Color::Rgb(90, 50, 165),
            dim: Color::Rgb(195, 160, 240),
            dim_selected: Color::Rgb(232, 220, 255),
            border: Color::Rgb(115, 75, 190),
            separator: Color::Rgb(70, 48, 115),
        },
        ColorTheme {
            name: "Sunset",
            highlight_bg: Color::Rgb(150, 52, 100),
            dim: Color::Rgb(225, 160, 185),
            dim_selected: Color::Rgb(255, 228, 238),
            border: Color::Rgb(175, 65, 120),
            separator: Color::Rgb(100, 42, 72),
        },
    ];

    pub fn dim_fg(&self, selected: bool) -> Color {
        if selected {
            self.dim_selected
        } else {
            self.dim
        }
    }
}

fn util_color(pct: f64) -> Color {
    if pct >= 100.0 {
        Color::Red
    } else if pct >= 80.0 {
        Color::Yellow
    } else {
        Color::Green
    }
}

fn provider_color(id: &str) -> Color {
    match id {
        "claude_code" | "anthropic_api" => Color::Rgb(235, 125, 78),
        "codex" | "opencode" | "go" | "zen" | "opencode_other" => Color::Rgb(86, 214, 170),
        "gemini" | "antigravity" => Color::Rgb(94, 164, 255),
        "github_copilot" | "copilot" => Color::Rgb(192, 125, 255),
        "deepseek" => Color::Rgb(80, 145, 255),
        "elevenlabs" => Color::Rgb(245, 185, 75),
        "llama_cpp" => Color::Rgb(95, 210, 220),
        "hermes" => Color::Rgb(235, 105, 175),
        _ => Color::Rgb(125, 200, 245),
    }
}

fn gradient_bar(ratio: f64, width: usize) -> Vec<Span<'static>> {
    let filled = (ratio.clamp(0.0, 1.0) * width as f64).round() as usize;
    (0..width)
        .map(|index| {
            if index >= filled {
                return Span::styled("░", Style::default().fg(Color::Rgb(55, 68, 82)));
            }

            let position = index as f64 / width.saturating_sub(1).max(1) as f64;
            let (red, green, blue) = if position < 0.5 {
                let blend = position * 2.0;
                (255, (70.0 + 165.0 * blend) as u8, 70)
            } else {
                let blend = (position - 0.5) * 2.0;
                (
                    (255.0 - 180.0 * blend) as u8,
                    235,
                    (70.0 + 125.0 * blend) as u8,
                )
            };
            Span::styled("█", Style::default().fg(Color::Rgb(red, green, blue)))
        })
        .collect()
}

fn gradient_quota_line(ratio: f64, utilization: f64, suffix: String) -> Line<'static> {
    let mut spans = gradient_bar(ratio, BAR_WIDTH);
    spans.push(Span::styled(
        suffix,
        Style::default()
            .fg(util_color(utilization))
            .add_modifier(Modifier::BOLD),
    ));
    Line::from(spans)
}

pub fn render(f: &mut Frame, app: &App) {
    let area = f.area();
    let theme = app.theme();

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(0),
            Constraint::Length(6),
            Constraint::Length(3),
        ])
        .split(area);

    render_header(f, chunks[0]);
    render_table(f, chunks[1], app, theme);
    render_detail(f, chunks[2], app, theme);
    render_footer(f, chunks[3], app, theme);

    if app.show_help {
        render_help(f, area);
    }
}

fn render_header(f: &mut Frame, area: Rect) {
    let now = Local::now().format("%Y-%m-%d %H:%M:%S");
    let title = format!(" ⬡ AI Token Dashboard  ·  {} ", now);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::Cyan));
    let para = Paragraph::new(title)
        .block(block)
        .alignment(Alignment::Center)
        .style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        );
    f.render_widget(para, area);
}

fn render_table(f: &mut Frame, area: Rect, app: &App, theme: &ColorTheme) {
    let header_cells = ["Provider", "Quota / usage status", "Tokens/mo", "Cost", "Plan", "Next reset"]
        .iter()
        .map(|h| {
            Cell::from(*h).style(
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            )
        });
    let header = Row::new(header_cells).height(1).bottom_margin(1);

    // Local tools come first, then the desktop group. Insert a visual separator bar
    // at the boundary; it never receives selection (selection indexes app.infos).
    let local_count = app
        .infos
        .iter()
        .filter(|i| !crate::adapters::is_desktop(i.id))
        .count();
    let has_desktop = local_count < app.infos.len();

    let mut rows: Vec<Row> = Vec::with_capacity(app.infos.len() + 1);
    for (i, info) in app.infos.iter().enumerate() {
        if has_desktop && i == local_count {
            rows.push(group_separator_row(theme));
        }
        rows.push(build_row(info, i == app.selected, app.eur_per_usd, theme));
    }

    // Display index of the selected row shifts by 1 once we're past the separator.
    let display_selected = if has_desktop && app.selected >= local_count {
        app.selected + 1
    } else {
        app.selected
    };

    let widths = [
        Constraint::Length(19),
        Constraint::Fill(3),
        Constraint::Length(12),
        Constraint::Length(10),
        Constraint::Fill(1),
        Constraint::Length(14),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(theme.border))
                .title(Span::styled(
                    " Usage overview ",
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                )),
        )
        .row_highlight_style(
            Style::default()
                .bg(theme.highlight_bg)
                .add_modifier(Modifier::BOLD),
        );

    let mut state = TableState::default();
    state.select(Some(display_selected));
    f.render_stateful_widget(table, area, &mut state);
}

/// A non-selectable bar separating the local tools from the remote desktop group.
fn group_separator_row(theme: &ColorTheme) -> Row<'static> {
    let label = Cell::from("─ Desktop (ssh) ─").style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    );
    // Extend the rule across the remaining columns so it reads as one full-width line.
    let fill = || Cell::from("─".repeat(40)).style(Style::default().fg(theme.separator));
    Row::new(vec![label, fill(), fill(), fill(), fill(), fill()]).height(1)
}

/// Returns (cell, row_height).
fn quota_cell_for(info: &AppInfo, theme: &ColorTheme, selected: bool) -> (Cell<'static>, u16) {
    match &info.status {
        AppStatus::Active {
            today,
            month,
            session_util,
            week_util,
            all_utils,
            ..
        } => {
            if !all_utils.is_empty() {
                multi_quota_cell(all_utils, theme)
            } else {
                match (session_util.as_ref(), week_util.as_ref()) {
                    (Some(session), Some(week)) => dual_quota_cell(session, week),
                    (Some(u), None) | (None, Some(u)) => {
                        (quota_bar_cell(u.utilization, &u.label), 1)
                    }
                    (None, None) => match info.pct_weekly() {
                        Some(ratio) => {
                            let pct = ratio * 100.0;
                            let remaining = (100.0 - pct).max(0.0);
                            (
                                Cell::from(gradient_quota_line(
                                    remaining / 100.0,
                                    pct,
                                    format!(" {:3.0}%left mo", remaining),
                                )),
                                1,
                            )
                        }
                        None => match (info.pct_daily(), info.today_total()) {
                            (Some(ratio), Some(n)) => {
                                let pct = ratio * 100.0;
                                (
                                    Cell::from(gradient_quota_line(
                                        ratio,
                                        pct,
                                        format!(" {:3.0}% {:>8}", pct, fmt_tokens(n)),
                                    )),
                                    1,
                                )
                            }
                            _ => {
                                // Active but nothing numeric to show: surface the
                                // status message (e.g. Cursor's expired-token
                                // note) instead of a bare dash.
                                let text = if !info.status_message.is_empty() {
                                    truncate_cells(&info.status_message, 44)
                                } else {
                                    usage_text(today.as_ref(), month.as_ref())
                                };
                                (
                                    Cell::from(text)
                                        .style(Style::default().fg(theme.dim_fg(selected))),
                                    1,
                                )
                            }
                        },
                    },
                }
            }
        }
        AppStatus::QuotaExhausted { .. } => (
            Cell::from("█ EXHAUSTED")
                .style(Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
            1,
        ),
        AppStatus::InstalledNoSource => {
            let text = if info.status_message.is_empty() {
                "─ no data".to_string()
            } else {
                truncate_cells(&info.status_message, 44)
            };
            (
                Cell::from(text).style(Style::default().fg(theme.dim_fg(selected))),
                1,
            )
        }
        AppStatus::NotInstalled => (
            Cell::from("✗ not installed").style(Style::default().fg(Color::Red)),
            1,
        ),
        AppStatus::Unsupported => (
            Cell::from("? unsupported").style(Style::default().fg(theme.dim_fg(selected))),
            1,
        ),
    }
}

fn build_row(info: &AppInfo, selected: bool, eur_per_usd: f64, theme: &ColorTheme) -> Row<'static> {
    let (glyph, color) = match &info.status {
        AppStatus::Active { .. } => ("\u{f058}", Color::Green),
        AppStatus::QuotaExhausted { .. } => ("\u{f05e}", Color::Red),
        AppStatus::InstalledNoSource => ("\u{f071}", Color::Yellow),
        AppStatus::NotInstalled => ("\u{f056}", theme.dim_fg(selected)),
        AppStatus::Unsupported => ("\u{f059}", Color::LightBlue),
    };
    let name_color = provider_color(info.id);
    let name_cell = Cell::from(Line::from(vec![
        Span::styled(glyph, Style::default().fg(color)),
        Span::styled(
            format!(" {}", info.display_name),
            Style::default().fg(name_color).add_modifier(Modifier::BOLD),
        ),
    ]));
    let missing = |label| Cell::from(label).style(Style::default().fg(theme.dim_fg(selected)));
    let plan_cell = match &info.plan {
        Some(plan) => Cell::from(capitalize(plan)).style(Style::default().fg(Color::Cyan)),
        None => missing("─"),
    };

    let (quota_cell, height) = quota_cell_for(info, theme, selected);

    match &info.status {
        AppStatus::Active {
            today: _, month, ..
        } => {
            let tokens_cell = match month.as_ref().map(|m| m.total()) {
                // Show explicit 0 when the source exists but had no usage.
                Some(t) => {
                    Cell::from(fmt_tokens(t)).style(Style::default().fg(Color::Rgb(205, 150, 255)))
                }
                _ => missing("─"),
            };

            let cost_cell = cost_cell(info, month.as_ref(), eur_per_usd, theme);

            let reset_cell = match next_reset(info) {
                Some(t) => Cell::from(format_reset(Some(&t)))
                    .style(Style::default().fg(Color::Rgb(100, 190, 245))),
                None => missing("─"),
            };

            Row::new(vec![
                name_cell,
                quota_cell,
                tokens_cell,
                cost_cell,
                plan_cell,
                reset_cell,
            ])
            .height(height)
        }
        AppStatus::QuotaExhausted { reset_at, .. } => {
            let reset_cell = match reset_at {
                Some(reset) => Cell::from(format_reset(Some(reset))).style(Style::default().fg(Color::Red)),
                None => missing("─"),
            };
            Row::new(vec![
                name_cell,
                quota_cell,
                missing("─"),
                cost_cell(info, None, eur_per_usd, theme),
                plan_cell,
                reset_cell,
            ])
            .height(height)
        }
        _ => Row::new(vec![
            name_cell,
            quota_cell,
            missing("─"),
            cost_cell(info, None, eur_per_usd, theme),
            plan_cell,
            missing("─"),
        ])
        .height(height),
    }
}

fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Earliest reset still in the future; an expired window (e.g. an idle 5h
/// session) has nothing pending, so the next real reset is shown instead.
fn next_reset(info: &AppInfo) -> Option<chrono::DateTime<Utc>> {
    let AppStatus::Active {
        session_util,
        week_util,
        all_utils,
        ..
    } = &info.status
    else {
        return None;
    };
    let now = Utc::now();
    all_utils
        .iter()
        .chain(session_util.as_ref())
        .chain(week_util.as_ref())
        .map(|u| u.resets_at)
        .chain(info.next_reset)
        .filter(|t| *t > now)
        .min()
}

fn quota_bar_cell(utilization: f64, window_label: &str) -> Cell<'static> {
    let remaining = (100.0 - utilization).max(0.0);
    Cell::from(gradient_quota_line(
        remaining / 100.0,
        utilization,
        format!(" {:3.0}%left {}", remaining, window_label),
    ))
}

fn dual_quota_cell(
    session: &crate::model::UtilizationWindow,
    week: &crate::model::UtilizationWindow,
) -> (Cell<'static>, u16) {
    let rem1 = (100.0 - session.utilization).max(0.0);
    let rem2 = (100.0 - week.utilization).max(0.0);
    (
        Cell::from(vec![
            gradient_quota_line(
                rem1 / 100.0,
                session.utilization,
                format!(" {:3.0}%left {}", rem1, session.label),
            ),
            gradient_quota_line(
                rem2 / 100.0,
                week.utilization,
                format!(" {:3.0}%left {}", rem2, week.label),
            ),
        ]),
        2,
    )
}

fn multi_quota_cell(
    utils: &[crate::model::UtilizationWindow],
    theme: &ColorTheme,
) -> (Cell<'static>, u16) {
    if utils.is_empty() {
        return (
            Cell::from("─").style(Style::default().fg(theme.separator)),
            1,
        );
    }
    let height = utils.len() as u16;
    let lines = utils
        .iter()
        .map(|u| {
            let remaining = (100.0 - u.utilization).max(0.0);
            gradient_quota_line(
                remaining / 100.0,
                u.utilization,
                format!(" {:3.0}%left {}", remaining, u.label),
            )
        })
        .collect::<Vec<_>>();
    (Cell::from(lines), height)
}

fn is_free_plan(plan: Option<&str>) -> bool {
    match plan {
        None => true,
        Some(p) => {
            let lower = p.to_lowercase();
            lower == "free" || lower == "local" || lower.is_empty()
        }
    }
}

fn cost_cell(
    info: &AppInfo,
    month: Option<&crate::model::TokenBreakdown>,
    eur_per_usd: f64,
    theme: &ColorTheme,
) -> Cell<'static> {
    // Pay-per-use: show actual cost
    if let Some(m) = month {
        if m.cost_usd > 0.0 {
            let eur = m.cost_usd * eur_per_usd;
            let prefix = if m.cost_exact { "€" } else { "~€" };
            let text = if eur >= 1.0 {
                format!("{}{:.2}", prefix, eur)
            } else {
                format!("{}{:.3}", prefix, eur)
            };
            let color = if eur >= 10.0 {
                Color::Red
            } else if eur >= 3.0 {
                Color::Yellow
            } else {
                Color::Green
            };
            return Cell::from(text).style(Style::default().fg(color));
        }
    }
    // Subscription-based: show monthly subscription cost
    if let Some(cost) = info.subscription_cost_eur {
        if cost > 0.0 && !is_free_plan(info.plan.as_deref()) {
            let text = format!("€{:.2}/mo", cost);
            let color = if cost >= 20.0 {
                Color::Red
            } else if cost >= 10.0 {
                Color::Yellow
            } else {
                Color::Green
            };
            return Cell::from(text).style(Style::default().fg(color));
        }
    }
    let label = match info.plan.as_deref() {
        Some(plan) if plan.eq_ignore_ascii_case("free") => "Free",
        Some(plan) if plan.eq_ignore_ascii_case("local") => "Local",
        Some(plan) if plan == "prepaid" || plan == "pay-as-you-go" => "Per use",
        _ => "─",
    };
    Cell::from(label).style(Style::default().fg(theme.dim))
}

fn cost_stdout(
    info: &AppInfo,
    month: Option<&crate::model::TokenBreakdown>,
    eur_per_usd: f64,
) -> String {
    if let Some(m) = month {
        if m.cost_usd > 0.0 {
            let eur = m.cost_usd * eur_per_usd;
            let prefix = if m.cost_exact { "€" } else { "~€" };
            return if eur >= 1.0 {
                format!("{}{:.2}", prefix, eur)
            } else {
                format!("{}{:.3}", prefix, eur)
            };
        }
    }
    if let Some(cost) = info.subscription_cost_eur {
        if cost > 0.0 && !is_free_plan(info.plan.as_deref()) {
            return format!("€{:.2}/mo", cost);
        }
    }
    "─".to_string()
}

fn format_reset(reset_at: Option<&chrono::DateTime<Utc>>) -> String {
    match reset_at {
        None => "─".to_string(),
        Some(t) => {
            let now = Utc::now();
            if *t <= now {
                return "soon".to_string();
            }
            let remaining = *t - now;
            let total_secs = remaining.num_seconds();
            let h = total_secs / 3600;
            let m = (total_secs % 3600) / 60;
            let s = total_secs % 60;
            if h >= 24 {
                format!("in {}h", h)
            } else if h > 0 {
                format!("in {}h{}m", h, m)
            } else if m > 0 {
                format!("in {}m{}s", m, s)
            } else {
                format!("in {}s", s)
            }
        }
    }
}

fn render_detail(f: &mut Frame, area: Rect, app: &App, theme: &ColorTheme) {
    let info = app.infos.get(app.selected);
    let text = match info {
        None => vec![Line::from("Waiting for provider data")],
        Some(i) => {
            let mut spans = vec![Span::styled(
                i.display_name,
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )];
            if let Some(v) = &i.version {
                spans.push(Span::styled(
                    format!("  v{}", v),
                    Style::default().fg(theme.dim),
                ));
            }
            if let Some(p) = &i.binary_path {
                spans.push(Span::styled(
                    format!("  {}", p),
                    Style::default().fg(theme.dim),
                ));
            }
            let src = match &i.status {
                AppStatus::Active { source, .. } => Some(source.as_str()),
                AppStatus::QuotaExhausted { source, .. } => Some(source.as_str()),
                _ => None,
            };
            if let Some(s) = src {
                spans.push(Span::styled(
                    format!("  Source: {}", s),
                    Style::default().fg(theme.dim),
                ));
            }

            let identity = Line::from(std::mem::take(&mut spans));
            if let AppStatus::Active {
                today,
                month,
                all_utils,
                confidence,
                ..
            } = &i.status
            {
                if let Some(t) = today {
                    spans.push(Span::styled(
                        format!("Today: {} tokens", group_digits(t.total())),
                        Style::default().fg(Color::White),
                    ));
                }
                if let Some(m) = month {
                    spans.push(Span::styled(
                        format!("  This month: {} tokens", group_digits(m.total())),
                        Style::default().fg(Color::White),
                    ));
                }
                for u in all_utils {
                    let color = if u.utilization >= 100.0 {
                        Color::Red
                    } else if u.utilization >= 80.0 {
                        Color::Yellow
                    } else {
                        theme.dim
                    };
                    let remaining = (100.0 - u.utilization).max(0.0);
                    let reset = if u.resets_at <= Utc::now() {
                        "no active window".to_string()
                    } else {
                        format!("resets {}", format_reset(Some(&u.resets_at)))
                    };
                    spans.push(Span::styled(
                        format!("  {}: {:.0}% left, {}", u.label, remaining, reset),
                        Style::default().fg(color),
                    ));
                }
                match confidence {
                    Confidence::Low | Confidence::Unknown => {
                        spans.push(Span::styled(
                            "  ~approx",
                            Style::default().fg(Color::Yellow),
                        ));
                    }
                    Confidence::Medium => {
                        spans.push(Span::styled("  ~est", Style::default().fg(theme.dim)));
                    }
                    Confidence::High => {}
                }
            }

            let updated = i.last_updated.with_timezone(&Local).format("%H:%M:%S");
            let mut lines = vec![identity, Line::from(spans)];
            if !i.status_message.is_empty() {
                lines.push(Line::styled(i.status_message.as_str(), Style::default().fg(theme.dim)));
            }
            lines.push(Line::styled(
                format!("Source timestamp {updated}  │  /mo = configured subscription"),
                Style::default().fg(theme.dim),
            ));
            lines
        }
    };
    let para = Paragraph::new(text)
        .block(Block::default().borders(Borders::ALL).border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.border)).title(" Selected provider "))
        .wrap(Wrap { trim: true })
        .style(Style::default());
    f.render_widget(para, area);
}

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn render_footer(f: &mut Frame, area: Rect, app: &App, theme: &ColorTheme) {
    let refresh = format!("auto:{}s", app.refresh_seconds);
    let eur = if app.eur_per_usd > 0.0 {
        format!("  €/$ {:.4}", app.eur_per_usd)
    } else {
        String::new()
    };
    let status = if app.refreshing {
        let frame = SPINNER_FRAMES[app.spinner_frame % SPINNER_FRAMES.len()];
        Span::styled(
            format!("  {} refreshing…", frame),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            format!(
                "  ↻{}",
                app.last_refresh.with_timezone(&Local).format("%H:%M:%S")
            ),
            Style::default().fg(theme.dim),
        )
    };

    let key = |s: &'static str| Span::styled(s, Style::default().fg(Color::Yellow));
    let sep = || Span::styled("  ", Style::default());

    let text = Line::from(vec![
        key(" q"),
        Span::raw(" quit"),
        sep(),
        key("r"),
        Span::raw(" refresh"),
        sep(),
        key("↑↓/jk"),
        Span::raw(" select"),
        sep(),
        key("?"),
        Span::raw(" help"),
        sep(),
        key("F1/T"),
        Span::raw(" theme"),
        sep(),
        Span::styled(
            format!("[{}]", theme.name),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        sep(),
        Span::styled(refresh, Style::default().fg(theme.dim)),
        Span::styled(eur, Style::default().fg(theme.dim)),
        status,
    ]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border));
    let para = Paragraph::new(text).block(block);
    f.render_widget(para, area);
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

fn render_help(f: &mut Frame, area: Rect) {
    let popup = centered_rect(50, 55, area);
    f.render_widget(Clear, popup);
    let lines = vec![
        Line::from(vec![
            Span::styled(
                "Key",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("          Action"),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled("q / Ctrl+C", Style::default().fg(Color::Yellow)),
            Span::raw("    quit"),
        ]),
        Line::from(vec![
            Span::styled("r / R", Style::default().fg(Color::Yellow)),
            Span::raw("         force refresh"),
        ]),
        Line::from(vec![
            Span::styled("F1 / T", Style::default().fg(Color::Yellow)),
            Span::raw("       cycle color theme"),
        ]),
        Line::from(vec![
            Span::styled("↑ / k", Style::default().fg(Color::Yellow)),
            Span::raw("         select previous"),
        ]),
        Line::from(vec![
            Span::styled("↓ / j", Style::default().fg(Color::Yellow)),
            Span::raw("         select next"),
        ]),
        Line::from(vec![
            Span::styled("? / h", Style::default().fg(Color::Yellow)),
            Span::raw("         toggle this help"),
        ]),
        Line::from(""),
        Line::from(vec![Span::styled(
            "Detail bar",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )]),
        Line::from("  today / mo tokens, quota windows,"),
        Line::from("  confidence, source, last refresh"),
        Line::from(""),
        Line::from(vec![Span::styled(
            "Colors",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )]),
        Line::from(vec![
            Span::styled("  green ", Style::default().fg(Color::Green)),
            Span::raw("< 80%   "),
            Span::styled("yellow ", Style::default().fg(Color::Yellow)),
            Span::raw("≥ 80%   "),
            Span::styled("red ", Style::default().fg(Color::Red)),
            Span::raw("≥ 100%"),
        ]),
    ];
    let para = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .title(Span::styled(
                    " Help  ? to close ",
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ))
                .border_style(Style::default().fg(Color::Yellow)),
        )
        .style(Style::default().fg(Color::White));
    f.render_widget(para, popup);
}

pub fn render_once_stdout(infos: &[AppInfo], eur_per_usd: f64) {
    println!(
        "{:<16} {:<24} {:<12} {:<8} {:<14} Resets",
        "Tool", "Quota", "Tokens/mo", "Cost", "Plan"
    );
    println!("{}", "─".repeat(92));

    let mut desktop_header_done = false;
    for info in infos {
        if crate::adapters::is_desktop(info.id) && !desktop_header_done {
            desktop_header_done = true;
            println!("── Desktop (ssh) {}", "─".repeat(76));
        }
        match &info.status {
            AppStatus::Active {
                today,
                month,
                session_util,
                week_util,
                all_utils,
                ..
            } => {
                let resets_at = next_reset(info);

                let quota = if !all_utils.is_empty() {
                    all_utils
                        .iter()
                        .map(|u| {
                            let remaining = (100.0 - u.utilization).max(0.0);
                            let bar = progress_bar((remaining / 100.0).clamp(0.0, 1.0), 8);
                            format!("{} {:3.0}%left {}", bar, remaining, u.label)
                        })
                        .collect::<Vec<_>>()
                        .join(" / ")
                } else {
                    let q = quota_text(session_util.as_ref(), week_util.as_ref());
                    if q == "─" {
                        match (info.pct_daily(), info.today_total()) {
                            (Some(ratio), Some(n)) => {
                                let pct = ratio * 100.0;
                                let bar = progress_bar(ratio, 8);
                                format!("{} {:3.0}% {}", bar, pct, fmt_tokens(n))
                            }
                            _ if !info.status_message.is_empty() => {
                                truncate_cells(&info.status_message, 60)
                            }
                            _ => usage_text(today.as_ref(), month.as_ref()),
                        }
                    } else {
                        q
                    }
                };

                let tokens = match month.as_ref().map(|m| m.total()) {
                    Some(t) => fmt_tokens(t),
                    _ => "─".to_string(),
                };

                let cost = cost_stdout(info, month.as_ref(), eur_per_usd);

                let plan = info.plan.as_deref().map_or("─".to_string(), capitalize);
                let resets = format_reset(resets_at.as_ref());

                println!(
                    "{:<16} {:<28} {:<12} {:<8} {:<14} {}",
                    info.display_name, quota, tokens, cost, plan, resets
                );
            }
            AppStatus::QuotaExhausted { reset_at, .. } => {
                println!(
                    "{:<16} {:<28} {:<12} {:<8} {:<14} {}",
                    info.display_name,
                    "█ EXHAUSTED",
                    "─",
                    "─",
                    "─",
                    format_reset(reset_at.as_ref())
                );
            }
            AppStatus::InstalledNoSource => {
                let msg = if info.status_message.is_empty() {
                    "─ no data".to_string()
                } else {
                    truncate_cells(&info.status_message, 60)
                };
                println!("{:<16} {}", info.display_name, msg);
            }
            AppStatus::NotInstalled => {
                println!("{:<16} ✗ not installed", info.display_name);
            }
            AppStatus::Unsupported => {
                println!("{:<16} ? unsupported", info.display_name);
            }
        }
    }
}

fn quota_text(
    session_util: Option<&crate::model::UtilizationWindow>,
    week_util: Option<&crate::model::UtilizationWindow>,
) -> String {
    match (session_util, week_util) {
        (Some(session), Some(week)) => {
            let rem1 = (100.0 - session.utilization).max(0.0);
            let rem2 = (100.0 - week.utilization).max(0.0);
            let b1 = progress_bar((rem1 / 100.0).clamp(0.0, 1.0), 8);
            let b2 = progress_bar((rem2 / 100.0).clamp(0.0, 1.0), 8);
            format!(
                "{} {:3.0}%left {} / {} {:3.0}%left {}",
                b1, rem1, session.label, b2, rem2, week.label
            )
        }
        (Some(u), None) | (None, Some(u)) => {
            let remaining = (100.0 - u.utilization).max(0.0);
            let bar = progress_bar((remaining / 100.0).clamp(0.0, 1.0), BAR_WIDTH);
            format!("{} {:3.0}%left {}", bar, remaining, u.label)
        }
        (None, None) => "─".to_string(),
    }
}

/// Collapse a status message to one line and cap its width for the narrow
/// Quota column (the full text stays visible in the detail pane).
fn truncate_cells(s: &str, max_chars: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        return flat;
    }
    let mut out: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn usage_text(
    today: Option<&crate::model::TokenBreakdown>,
    month: Option<&crate::model::TokenBreakdown>,
) -> String {
    // Sources with zero usage render explicit zeros (today:0) — an empty "─"
    // is indistinguishable from a broken data source.
    if let Some(t) = today {
        format!("today:{}", fmt_tokens(t.total()))
    } else if let Some(m) = month {
        format!("mo:{}", fmt_tokens(m.total()))
    } else {
        "─".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::{cost_stdout, quota_text};
    use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown, UtilizationWindow};
    use chrono::Utc;

    fn info(plan: Option<&str>, subscription_cost_eur: Option<f64>) -> AppInfo {
        AppInfo {
            id: "test",
            display_name: "Test",
            binary_path: None,
            version: None,
            hourly_limit: None,
            daily_limit: None,
            weekly_limit: None,
            monthly_limit: None,
            status: AppStatus::Active {
                today: None,
                month: None,
                session_util: None,
                week_util: None,
                all_utils: vec![],
                source: "test".to_string(),
                confidence: Confidence::High,
            },
            status_message: String::new(),
            last_updated: Utc::now(),
            plan: plan.map(str::to_string),
            subscription_cost_eur,
            next_reset: None,
        }
    }

    #[test]
    fn free_plan_does_not_display_a_paid_subscription_cost() {
        let info = info(Some("free"), Some(18.40));
        assert_eq!(cost_stdout(&info, None, 0.9), "─");
    }

    #[test]
    fn unknown_cost_is_not_labelled_as_a_subscription() {
        let info = info(Some("AGY"), None);
        let month = TokenBreakdown {
            input: 100,
            output: 0,
            cache_creation: 0,
            cache_read: 0,
            cost_usd: 0.0,
            cost_exact: false,
        };
        assert_eq!(cost_stdout(&info, Some(&month), 0.9), "─");
    }

    #[test]
    fn stdout_quota_matches_tui_remaining_semantics() {
        let window = UtilizationWindow {
            utilization: 25.0,
            resets_at: Utc::now(),
            label: "5h".to_string(),
        };
        let text = quota_text(Some(&window), None);
        assert!(text.contains("75%left 5h"), "unexpected quota text: {text}");
    }
}
