use std::time::Duration;

use tui_big_text::{BigText, PixelSize};
use tuikit::widgets::textfx;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::core::state::SavedFilter;
use crate::core::{
    AppState, AppTheme, ElementFilter, Feed, HitAction, HitRegion, LinkKind, LoadError, LoadStage,
    Loadable, MediaKind, MediaSpec, PickerMode, Screen, Source, days_in_month,
};
use crate::render::images::ImageRenderer;

pub fn draw(frame: &mut Frame<'_>, state: &mut AppState, images: &mut ImageRenderer) {
    let area = frame.area();
    let theme = state.theme();
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.bg).fg(theme.fg)),
        area,
    );
    state.hitmap.clear();
    state.zen_focus = None;
    if area.width < 24 || area.height < 7 {
        frame.render_widget(
            Paragraph::new("gtw — terminal is too small")
                .alignment(Alignment::Center)
                .style(Style::default().fg(theme.error)),
            area,
        );
        return;
    }

    let show_nav = state.show_nav_sidebar && !state.zen_mode;
    let chunks = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(area);
    let mut regions = Vec::new();
    let main = chunks[0];
    let (body, nav_area) = if show_nav && main.width >= 60 {
        let split = Layout::horizontal([Constraint::Length(34), Constraint::Min(20)]).split(main);
        (split[1], Some(split[0]))
    } else {
        (main, None)
    };

    if let Some(nav_area) = nav_area {
        draw_nav(frame, state, nav_area, theme, &mut regions);
    }

    if state.screen == Screen::Article {
        state.update_article_heading_anim();
    }

    state.article_view_height = body.height.saturating_sub(7).max(4);
    state.list_view_height = body.height.saturating_sub(4).max(1);

    match state.screen {
        Screen::Home => draw_home(frame, state, body, theme, images, &mut regions),
        Screen::Article => draw_article(frame, state, body, theme, images, &mut regions),
        Screen::Bookmarks => draw_bookmarks(frame, state, body, theme, &mut regions),
        Screen::History => draw_history(frame, state, body, theme, &mut regions),
        Screen::Lists | Screen::ListDetail => {
            draw_lists_workspace(frame, state, body, theme, &mut regions)
        }
    }

    if !state.zen_mode {
        draw_footer(frame, state, chunks[1], theme);
    }
    if state.picker.is_some() {
        draw_picker_overlay(frame, state, area, theme, images, &mut regions);
    }
    if state.overlay != crate::core::Overlay::None {
        draw_overlay(frame, state, area, theme, images, &mut regions);
    }
    if state.zen_mode {
        apply_zen_dim(frame, state, area, body);
    }
    draw_toast(frame, state, area, theme);
    state.hitmap.extend(regions);
}

fn blend_channel(a: u8, b: u8, t: f32) -> u8 {
    let t = t.clamp(0.0, 1.0);
    ((a as f32) + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
}

fn blend_color(a: Color, b: Color, t: f32) -> Color {
    match (a, b) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => Color::Rgb(
            blend_channel(r1, r2, t),
            blend_channel(g1, g2, t),
            blend_channel(b1, b2, t),
        ),
        _ => if t >= 0.5 { b } else { a },
    }
}

fn apply_zen_dim(frame: &mut Frame<'_>, state: &AppState, area: Rect, body: Rect) {
    let dim = state.zen_dim.clamp(0.0, 1.0);
    if dim <= 0.0 || !state.zen_mode {
        return;
    }
    if state.picker.is_some() || state.overlay != crate::core::Overlay::None {
        return;
    }
    let focus = state.zen_focus.unwrap_or(Rect::new(
        body.x,
        body.y,
        body.width,
        state.zen_lines.min(body.height),
    ));
    let bg = state.theme().bg;
    let buf = frame.buffer_mut();
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            let in_focus = x >= focus.x
                && x < focus.right()
                && y >= focus.y
                && y < focus.bottom();
            if in_focus {
                continue;
            }
            if let Some(cell) = buf.cell_mut((x, y)) {
                let fg = cell.fg;
                let cbg = cell.bg;
                cell.set_fg(blend_color(fg, bg, dim));
                cell.set_bg(blend_color(cbg, bg, dim));
            }
        }
    }
}

fn hit(regions: &mut Vec<HitRegion>, area: Rect, action: HitAction, z: u8) {
    if area.width > 0 && area.height > 0 {
        regions.push(HitRegion { area, action, z });
    }
}

/// The letters of the "gtw" wordmark logo, rendered one BigText glyph each.
const LOGO_LETTERS: [&str; 3] = ["g", "t", "w"];

/// Each letter gets its own accent color; the hue drifts once every 5
/// seconds (the app's ~40ms loop tick gives ~125 ticks per period).
const LOGO_HUE_SPREAD_DEG: f32 = 30.0;
const LOGO_HUE_DRIFT_DEG: f32 = 45.0;
const LOGO_HUE_DRIFT_PERIOD_TICKS: u64 = 125;

fn logo_letter_color(base: Color, index: usize, tick: u64) -> Color {
    let periods = tick / LOGO_HUE_DRIFT_PERIOD_TICKS;
    hueshift(
        base,
        LOGO_HUE_SPREAD_DEG * (index as f32 + 1.0) + LOGO_HUE_DRIFT_DEG * periods as f32,
    )
}

/// Shift a color's hue by `degrees` (0–360), wrapping around the circle.
/// Non-RGB colors are returned unchanged.
fn hueshift(color: Color, degrees: f32) -> Color {
    let Color::Rgb(r, g, b) = color else {
        return color;
    };
    let (hue, sat, val) = rgb_to_hsv(r, g, b);
    let (r, g, b) = hsv_to_rgb((hue + degrees).rem_euclid(360.0), sat, val);
    Color::Rgb(r, g, b)
}

fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let value = max;
    let saturation = if max == 0.0 { 0.0 } else { delta / max };
    let hue = if delta == 0.0 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    (hue.rem_euclid(360.0), saturation, value)
}

fn hsv_to_rgb(hue: f32, sat: f32, val: f32) -> (u8, u8, u8) {
    let c = val * sat;
    let hp = hue / 60.0;
    let x = c * (1.0 - ((hp % 2.0) - 1.0).abs());
    let (r1, g1, b1) = match hp.floor() as i32 % 6 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = val - c;
    let clamp = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (clamp(r1), clamp(g1), clamp(b1))
}

fn draw_nav(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    regions: &mut Vec<HitRegion>,
) {
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.pane_bg).fg(theme.fg)),
        area,
    );
    if area.height < 3 || area.width < 8 {
        return;
    }

    // The logo: the "gtw" wordmark using ratatui-bigtext, centered in the
    // left pane. Each letter gets its own accent color and drifts its hue
    // once every 5 seconds.
    let header_h =
        if area.height >= 14 { 5u16 } else { 4u16 }.min(area.height.saturating_sub(8).max(3));
    let letter_w = 8_u16.div_ceil(2); // Quadrant: 8-pixel glyph in 2x2 cells.
    let logo_w = (letter_w * LOGO_LETTERS.len() as u16).min(area.width);
    let logo_x = area.x + area.width.saturating_sub(logo_w) / 2;
    for (i, &letter) in LOGO_LETTERS.iter().enumerate() {
        let rect = Rect::new(logo_x + i as u16 * letter_w, area.y, letter_w, header_h);
        let big = BigText::builder()
            .pixel_size(PixelSize::Quadrant)
            .style(
                Style::default()
                    .fg(logo_letter_color(theme.accent, i, state.tick))
                    .bg(theme.pane_bg)
                    .add_modifier(Modifier::BOLD),
            )
            .lines(vec![Line::from(letter)])
            .build();
        frame.render_widget(big, rect);
    }

    // Navigation items (below the logo).
    let mut y = area.y.saturating_add(header_h).saturating_add(1);
    let nav_focused = state.pane_focus == crate::core::state::PaneFocus::Nav;
    for (idx, (screen, icon, label)) in AppState::NAV_ITEMS.iter().enumerate() {
        if y >= area.bottom().saturating_sub(1) {
            break;
        }
        let active = state.screen == *screen
            || (*screen == Screen::Lists
                && (state.screen == Screen::Lists || state.screen == Screen::ListDetail));
        let selected = nav_focused && state.nav_index == idx;
        let highlighted = active || selected;
        let bar_style = if selected {
            Style::default()
                .fg(theme.fg_bright)
                .bg(theme.pane_bg)
                .add_modifier(Modifier::BOLD)
        } else if active {
            Style::default()
                .fg(theme.accent)
                .bg(theme.pane_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.pane_bg).bg(theme.pane_bg)
        };
        let text_style = if selected {
            Style::default()
                .fg(theme.fg_bright)
                .bg(theme.pane_bg)
                .add_modifier(if active {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                })
        } else if active {
            Style::default()
                .fg(theme.accent)
                .bg(theme.pane_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.fg_dim).bg(theme.pane_bg)
        };
        let bar = if highlighted { "▍" } else { " " };
        frame.render_widget(
            Paragraph::new(Span::styled(bar, bar_style)).style(Style::default().bg(theme.pane_bg)),
            Rect::new(area.x, y, 1.min(area.width), 1),
        );
        let text = format!(" {icon} {label}");
        frame.render_widget(
            Paragraph::new(truncate(&text, area.width.saturating_sub(2) as usize))
                .style(text_style),
            Rect::new(area.x.saturating_add(1), y, area.width.saturating_sub(1), 1),
        );
        hit(
            regions,
            Rect::new(area.x, y, area.width, 1),
            HitAction::Sidebar(*screen),
            3,
        );
        y += 1;
    }

    // Day's top 5 trending posts (Most read), opened with 1-5 in a new tab.
    let trending = state.trending_titles();
    if !trending.is_empty() && y + 2 < area.bottom() {
        y += 1;
        if y < area.bottom() {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    " Trending",
                    Style::default()
                        .fg(theme.secondary_accent)
                        .bg(theme.pane_bg)
                        .add_modifier(Modifier::BOLD),
                )))
                .style(Style::default().bg(theme.pane_bg)),
                Rect::new(area.x, y, area.width, 1),
            );
            y += 1;
        }
        for (i, title) in trending.iter().take(5).enumerate() {
            // Wrap long sentences across rows instead of truncating; each
            // item carries a bracketed article number.
            let width = area.width.saturating_sub(1).max(1);
            let line = Line::from(vec![
                Span::styled(" ", Style::default().bg(theme.pane_bg)),
                Span::styled(
                    "[",
                    Style::default()
                        .fg(theme.tertiary_accent)
                        .bg(theme.pane_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{}", i + 1),
                    Style::default()
                        .fg(theme.fg_bright)
                        .bg(theme.pane_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "] ",
                    Style::default()
                        .fg(theme.tertiary_accent)
                        .bg(theme.pane_bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    crate::core::text::display_text(title),
                    Style::default().fg(theme.fg).bg(theme.pane_bg),
                ),
            ]);
            let para = Paragraph::new(line)
                .wrap(Wrap { trim: true })
                .style(Style::default().bg(theme.pane_bg));
            let count = para.line_count(width).max(1);
            let avail = area.bottom().saturating_sub(y);
            if avail == 0 {
                break;
            }
            let h = count.min(avail as usize) as u16;
            frame.render_widget(para, Rect::new(area.x, y, width, h));
            y += h;
        }
    }
}

fn draw_lists_workspace(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    regions: &mut Vec<HitRegion>,
) {
    if area.width < 50 {
        draw_lists(frame, state, area, theme, regions);
        return;
    }
    let split =
        Layout::horizontal([Constraint::Percentage(42), Constraint::Percentage(58)]).split(area);
    draw_lists(frame, state, split[0], theme, regions);
    draw_list_detail(frame, state, split[1], theme, regions);
}

fn row(area: Rect, y: u16) -> Rect {
    Rect::new(area.x, y, area.width, 1)
}

fn spinner(state: &AppState) -> &'static str {
    textfx::spinner_glyph(state.tick as usize)
}

fn truncate(text: &str, max: usize) -> String {
    let width = UnicodeWidthStr::width(text);
    if width <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

fn section_style(theme: AppTheme) -> Style {
    Style::default()
        .fg(theme.fg)
        .bg(theme.bg)
        .add_modifier(Modifier::BOLD)
}

fn pane(theme: AppTheme) -> Block<'static> {
    Block::default().style(Style::default().bg(theme.pane_bg).fg(theme.fg))
}

fn draw_footer(frame: &mut Frame<'_>, state: &AppState, area: Rect, theme: AppTheme) {
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.elevated_bg).fg(theme.fg_dim)),
        area,
    );
    let hint = if let Some(hover) = &state.hover {
        format!(
            "{} · {}",
            link_kind_label(hover.target.kind),
            truncate(&hover.target.label, 48)
        )
    } else {
        match state.screen {
            Screen::Home => {
                "[j/k] move · [enter] open · [←/→] date · [/] search · [?] help".to_string()
            }
            Screen::Article => {
                "[j/k] scroll · [alt+j/k] links · [/] search · [alt+e] outline · [esc] back"
                    .to_string()
            }
            Screen::Bookmarks | Screen::History => {
                "[j/k] move · [enter] open · [esc] back".to_string()
            }
            Screen::Lists => "[j/k] move · [enter] open · [n] new · [esc] back".to_string(),
            Screen::ListDetail => "[j/k] move · [enter] open · [d] remove · [esc] back".to_string(),
        }
    };
    let mut line = vec![Span::styled(
        format!(
            " {} ",
            truncate(&hint, area.width.saturating_sub(18) as usize)
        ),
        Style::default().fg(theme.fg_dim),
    )];
    if let Some(toast) = &state.toast
        && !toast.expired()
    {
        line.push(Span::styled(
            format!(" · {}", truncate(&toast.text, 28)),
            Style::default().fg(if toast.error {
                theme.error
            } else {
                theme.success
            }),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(line)), area);
    if let Some(activity) = state.activity.highest_priority() {
        let text = format!("{} {} ", spinner(state), truncate(&activity.label, 18));
        let width = text.width() as u16;
        frame.render_widget(
            Paragraph::new(text).style(Style::default().fg(theme.secondary_accent)),
            Rect::new(area.x + area.width.saturating_sub(width), area.y, width, 1),
        );
    }
}

fn draw_home(
    frame: &mut Frame<'_>,
    state: &mut AppState,
    area: Rect,
    theme: AppTheme,
    images: &mut ImageRenderer,
    regions: &mut Vec<HitRegion>,
) {
    let layout = Layout::vertical([Constraint::Length(1), Constraint::Min(4)]).split(area);
    draw_feed_nav(frame, state, layout[0], theme, regions);
    // Navigating to another date: replace the previous date's feed with a
    // centered spinner while the new date loads.
    let showing_stale = state.home.is_loading()
        && state
            .home
            .value()
            .is_some_and(|feed| feed.date != state.feed_date);
    if showing_stale {
        let label = state.feed_date.format("%A, %B %-d, %Y").to_string();
        frame.render_widget(
            Paragraph::new(format!("{} loading {}", spinner(state), label))
                .alignment(Alignment::Center)
                .style(Style::default().fg(theme.fg_dim).bg(theme.bg)),
            layout[1],
        );
        return;
    }
    if draw_load_state(frame, state, layout[1], &state.home, "today's Wikipedia") {
        return;
    }
    let Some(feed) = state.home.value_arc() else {
        return;
    };
    if area.width >= 118 {
        // Full-width: list on the left, sticky preview pinned to the right.
        let split =
            Layout::horizontal([Constraint::Min(50), Constraint::Length(41)]).split(layout[1]);
        draw_feed_list(frame, state, split[0], &feed, theme, images, regions);
        draw_feed_preview(frame, state, split[1], &feed, theme, images);
    } else {
        // Narrow: one row per story with a full-width preview pinned to the bottom.
        let preview_height = (layout[1].height / 3).clamp(6, 10);
        let split = Layout::vertical([Constraint::Min(3), Constraint::Length(preview_height)])
            .split(layout[1]);
        draw_feed_list(frame, state, split[0], &feed, theme, images, regions);
        draw_feed_preview(frame, state, split[1], &feed, theme, images);
    }
}

fn draw_feed_nav(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    regions: &mut Vec<HitRegion>,
) {
    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);
    if area.height == 0 {
        return;
    }
    let date = state.feed_date;
    let label = date.format("%A, %B %-d, %Y").to_string();
    let prev_label = date
        .pred_opt()
        .map(|d| d.format("%-d %b").to_string())
        .unwrap_or_default();
    let next_label = date
        .succ_opt()
        .map(|d| d.format("%-d %b").to_string())
        .unwrap_or_default();
    let left = format!("‹ {prev_label}");
    let right = format!("{next_label} ›");
    let left_width = left.width() as u16;
    let right_width = right.width() as u16;
    let label_width = label.width() as u16;

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                left.clone(),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("   ", Style::default()),
            Span::styled(
                label,
                Style::default()
                    .fg(theme.fg_bright)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("   ", Style::default()),
            Span::styled(
                right.clone(),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
        ]))
        .style(Style::default().bg(theme.bg)),
        row(area, area.y),
    );

    hit(
        regions,
        Rect::new(area.x, area.y, left_width, 1),
        HitAction::FeedPrev,
        4,
    );
    let date_x = area.x + left_width + 3;
    hit(
        regions,
        Rect::new(date_x, area.y, label_width, 1),
        HitAction::OpenCalendar,
        4,
    );
    let right_x = date_x + label_width + 3;
    hit(
        regions,
        Rect::new(right_x, area.y, right_width, 1),
        HitAction::FeedNext,
        4,
    );
}

fn draw_feed_list(
    frame: &mut Frame<'_>,
    state: &mut AppState,
    area: Rect,
    feed: &Feed,
    theme: AppTheme,
    images: &mut ImageRenderer,
    regions: &mut Vec<HitRegion>,
) {
    let flat = state.feed_items_flat();
    if flat.is_empty() {
        frame.render_widget(
            Paragraph::new("No stories for this date. Try another day or refresh.")
                .alignment(Alignment::Center)
                .style(Style::default().fg(theme.fg_dim).bg(theme.bg))
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum CardKind {
        Plain,
        Compact,
        Hero,
    }

    #[derive(Clone)]
    enum Row {
        Header {
            title: String,
        },
        Blank,
        Resume {
            title: String,
            summary: String,
        },
        Item {
            flat_index: usize,
            section: usize,
            item: usize,
            card: CardKind,
        },
    }

    let resume = state.last_read.as_ref().and_then(|(title, _, _)| {
        let title = title.trim();
        if title.is_empty() {
            return None;
        }
        let summary = state
            .library
            .value()
            .and_then(|lib| lib.articles.iter().find(|a| a.title == title))
            .map(|a| a.summary.clone())
            .unwrap_or_default();
        Some((title.to_string(), summary))
    });
    let mut inserted_resume = resume.is_none();

    let mut rows: Vec<Row> = Vec::new();
    let mut last_section: Option<usize> = None;
    let mut last_was_potd = false;
    for (flat_index, &(section_index, item_index)) in flat.iter().enumerate() {
        if last_section != Some(section_index) {
            if !inserted_resume
                && last_was_potd
                && let Some((title, summary)) = &resume
            {
                if !rows.is_empty() {
                    rows.push(Row::Blank);
                }
                rows.push(Row::Header {
                    title: "📖 Pick up where you left off".to_string(),
                });
                rows.push(Row::Blank);
                rows.push(Row::Resume {
                    title: title.clone(),
                    summary: summary.clone(),
                });
                inserted_resume = true;
            }
            if let Some(section) = feed.sections.get(section_index) {
                if !rows.is_empty() {
                    rows.push(Row::Blank);
                }
                rows.push(Row::Header {
                    title: section.kind.title().to_string(),
                });
                rows.push(Row::Blank);
            }
            last_section = Some(section_index);
            last_was_potd = feed
                .sections
                .get(section_index)
                .is_some_and(|s| s.kind == crate::core::FeedKind::PictureOfTheDay);
        }
        let Some(section) = feed.sections.get(section_index) else {
            continue;
        };
        let Some(item) = section.items.get(item_index) else {
            continue;
        };
        let card = if item.thumbnail.is_some() {
            if section.kind == crate::core::FeedKind::PictureOfTheDay {
                CardKind::Hero
            } else {
                CardKind::Compact
            }
        } else {
            CardKind::Plain
        };
        rows.push(Row::Item {
            flat_index,
            section: section_index,
            item: item_index,
            card,
        });
    }
    if !inserted_resume
        && last_was_potd
        && let Some((title, summary)) = &resume
    {
        if !rows.is_empty() {
            rows.push(Row::Blank);
        }
        rows.push(Row::Header {
            title: "📖 Pick up where you left off".to_string(),
        });
        rows.push(Row::Blank);
        rows.push(Row::Resume {
            title: title.clone(),
            summary: summary.clone(),
        });
    }

    let row_height = |row: &Row| -> u16 {
        match row {
            Row::Blank | Row::Header { .. } => 1,
            Row::Resume { .. } => {
                if area.width >= 44 {
                    4
                } else {
                    2
                }
            }
            Row::Item { card, .. } => match card {
                CardKind::Plain => 1,
                CardKind::Compact => {
                    if area.width >= 44 {
                        4
                    } else {
                        1
                    }
                }
                CardKind::Hero => {
                    if area.width >= 36 && area.height >= 14 {
                        16u16.min(area.height.saturating_sub(6)).max(12)
                    } else if area.width >= 44 {
                        4
                    } else {
                        1
                    }
                }
            },
        }
    };

    let total_height: usize = rows.iter().map(|r| row_height(r) as usize).sum();
    let selected = flat
        .iter()
        .position(|&(section, item)| section == state.feed_section && item == state.feed_item)
        .unwrap_or(0);
    let selected_top: usize = rows
        .iter()
        .map(|row| {
            let h = row_height(row) as usize;
            let is_selected =
                matches!(row, Row::Item { flat_index, .. } if *flat_index == selected);
            (h, is_selected)
        })
        .scan(0usize, |acc, (h, is_selected)| {
            let top = *acc;
            *acc += h;
            Some((top, h, is_selected))
        })
        .find_map(|(top, _, is_selected)| if is_selected { Some(top) } else { None })
        .unwrap_or(0);
    let selected_height: usize = rows
        .iter()
        .find_map(|row| match row {
            Row::Item { flat_index, .. } if *flat_index == selected => {
                Some(row_height(row) as usize)
            }
            _ => None,
        })
        .unwrap_or(1);

    let mut scroll = state.feed_scroll as usize;
    let visible = area.height as usize;
    if selected_top < scroll {
        scroll = selected_top.saturating_sub(1);
    } else if selected_top + selected_height > scroll + visible {
        scroll = (selected_top + selected_height).saturating_sub(visible);
    }
    let max_scroll = total_height.saturating_sub(visible);
    scroll = scroll.min(max_scroll);
    state.feed_scroll = scroll as u16;

    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);

    let mut virtual_y: usize = 0;
    for row in &rows {
        let h = row_height(row) as usize;
        let row_top = virtual_y;
        let row_bottom = virtual_y + h;
        virtual_y = row_bottom;

        if row_bottom <= scroll {
            continue;
        }
        if row_top >= scroll + visible {
            break;
        }

        let draw_top = row_top.saturating_sub(scroll);
        let visible_top = scroll.saturating_sub(row_top);
        let visible_bottom = (scroll + visible).min(row_bottom) - row_top;
        let draw_h = visible_bottom.saturating_sub(visible_top);
        if draw_h == 0 {
            continue;
        }
        let rect = Rect::new(area.x, area.y + draw_top as u16, area.width, draw_h as u16);

        match row {
            Row::Blank => {
                frame.render_widget(
                    Paragraph::new("").style(Style::default().bg(theme.bg)),
                    rect,
                );
            }
            Row::Header { title } => {
                if visible_top == 0 {
                    frame.render_widget(
                        Paragraph::new(Line::from(vec![
                            Span::styled("  ", Style::default().bg(theme.bg)),
                            Span::styled(
                                title.to_uppercase(),
                                Style::default()
                                    .fg(theme.secondary_accent)
                                    .bg(theme.bg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ]))
                        .style(Style::default().bg(theme.bg).fg(theme.fg)),
                        Rect::new(rect.x, rect.y, rect.width, 1),
                    );
                }
            }
            Row::Resume { title, summary } => {
                let full_rect = Rect::new(
                    area.x,
                    area.y + row_top.saturating_sub(scroll) as u16,
                    area.width,
                    h as u16,
                );
                let draw_rect = full_rect.intersection(area);
                if draw_rect.height == 0 {
                    continue;
                }
                draw_feed_resume_card(frame, title, summary, full_rect, area, theme);
                hit(regions, draw_rect, HitAction::ResumeLastRead, 2);
            }
            Row::Item {
                flat_index,
                section: section_index,
                item: item_index,
                card,
            } => {
                let Some(section) = feed.sections.get(*section_index) else {
                    continue;
                };
                let Some(item) = section.items.get(*item_index) else {
                    continue;
                };
                let selected_item = *flat_index == selected;
                let full_rect = Rect::new(
                    area.x,
                    area.y + row_top.saturating_sub(scroll) as u16,
                    area.width,
                    h as u16,
                );
                // Clip to visible area for hit-testing and drawing.
                let draw_rect = full_rect.intersection(area);
                if draw_rect.height == 0 {
                    continue;
                }

                match card {
                    CardKind::Plain => {
                        draw_feed_plain_item(frame, item, draw_rect, selected_item, theme);
                    }
                    CardKind::Compact => {
                        if h == 1 {
                            draw_feed_plain_item(frame, item, draw_rect, selected_item, theme);
                        } else {
                            draw_feed_compact_card(
                                frame,
                                state,
                                item,
                                full_rect,
                                area,
                                selected_item,
                                theme,
                                images,
                            );
                        }
                    }
                    CardKind::Hero => {
                        if h <= 4 {
                            if h == 1 {
                                draw_feed_plain_item(frame, item, draw_rect, selected_item, theme);
                            } else {
                                draw_feed_compact_card(
                                    frame,
                                    state,
                                    item,
                                    full_rect,
                                    area,
                                    selected_item,
                                    theme,
                                    images,
                                );
                            }
                        } else {
                            draw_feed_hero_card(
                                frame,
                                state,
                                item,
                                full_rect,
                                area,
                                selected_item,
                                theme,
                                images,
                            );
                        }
                    }
                }

                hit(
                    regions,
                    draw_rect,
                    HitAction::FeedItem {
                        section: *section_index,
                        item: *item_index,
                    },
                    2,
                );
            }
        }
    }

    if total_height > visible && visible > 0 {
        let track = area.height as usize;
        let thumb_h = (track * visible / total_height).max(1);
        let start = track * scroll / total_height;
        for index in 0..track {
            let ch = if index >= start && index < start + thumb_h {
                "▐"
            } else {
                " "
            };
            frame.render_widget(
                Paragraph::new(ch).style(Style::default().fg(theme.muted_border).bg(theme.bg)),
                Rect::new(area.right().saturating_sub(1), area.y + index as u16, 1, 1),
            );
        }
    }
}

fn draw_feed_resume_card(
    frame: &mut Frame<'_>,
    title: &str,
    summary: &str,
    full_rect: Rect,
    visible_area: Rect,
    theme: AppTheme,
) {
    let draw_rect = full_rect.intersection(visible_area);
    if draw_rect.is_empty() {
        return;
    }
    let bg = theme.pane_bg;
    frame.render_widget(Block::default().style(Style::default().bg(bg)), draw_rect);

    let inner = Rect::new(
        full_rect.x + 2,
        full_rect.y,
        full_rect.width.saturating_sub(4),
        full_rect.height,
    );
    if inner.width < 8 || inner.height < 1 {
        return;
    }

    let title_line = truncate(
        &crate::core::text::display_text(title),
        inner.width as usize,
    );
    let summary_line = truncate(&summary.replace('\n', " "), inner.width as usize);

    let lines = [
        (
            title_line,
            Style::default()
                .fg(theme.fg_bright)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
        (summary_line, Style::default().fg(theme.fg_dim).bg(bg)),
        (
            "Press Enter to resume".to_string(),
            Style::default().fg(theme.secondary_accent).bg(bg),
        ),
    ];

    for (i, (text, style)) in lines.iter().enumerate() {
        let y = inner.y + i as u16;
        if y >= inner.bottom() || y < visible_area.y || y >= visible_area.bottom() {
            continue;
        }
        frame.render_widget(
            Paragraph::new(text.clone()).style(*style),
            Rect::new(inner.x, y, inner.width, 1),
        );
    }
}

fn draw_feed_plain_item(
    frame: &mut Frame<'_>,
    item: &crate::core::FeedItem,
    row_area: Rect,
    selected: bool,
    theme: AppTheme,
) {
    let bg = theme.bg;
    let fg = if selected { theme.fg_bright } else { theme.fg };
    let marker = if selected { " ▸ " } else { "   " };
    let available = row_area.width.saturating_sub(5) as usize;
    let title_w = (available / 2).max(12).min(available.saturating_sub(8));
    let display_title = crate::core::text::display_text(&item.title);
    let title = truncate(&display_title, title_w);
    let mut spans = vec![
        Span::styled(
            marker,
            Style::default()
                .fg(theme.accent)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            title,
            Style::default().fg(fg).bg(bg).add_modifier(if selected {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
        ),
    ];
    if !item.extract.is_empty() && available > title_w + 6 {
        let hint_w = available.saturating_sub(title_w + 3);
        spans.push(Span::styled("  ", Style::default().bg(bg)));
        spans.push(Span::styled(
            truncate(&item.extract.replace('\n', " "), hint_w),
            Style::default().fg(theme.fg_dim).bg(bg),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(bg).fg(fg)),
        row_area,
    );
    if selected && row_area.width > 1 {
        frame.render_widget(
            Paragraph::new("▍").style(Style::default().fg(theme.accent).bg(bg)),
            Rect::new(row_area.x, row_area.y, 1, 1),
        );
    }
}

fn draw_feed_thumbnail(
    frame: &mut Frame<'_>,
    state: &AppState,
    item: &crate::core::FeedItem,
    area: Rect,
    theme: AppTheme,
    images: &mut ImageRenderer,
    _selected: bool,
) {
    if area.width < 2 || area.height < 2 {
        return;
    }
    let bg = theme.elevated_bg;
    frame.render_widget(Block::default().style(Style::default().bg(bg)), area);
    let Some(url) = &item.thumbnail else {
        return;
    };
    let key = MediaSpec::new(url.clone(), MediaKind::Image).key();
    match state.images.get(&key) {
        Some(Loadable::Ready { value, .. }) => {
            let frame_index = value.frame_at(Duration::from_millis(state.tick * 40)).0;
            let (iw, ih) = value
                .frames
                .first()
                .map(|f| (f.width(), f.height()))
                .unwrap_or((100, 75));
            let centered = crate::render::images::ImageRenderer::fit_centered(area, iw, ih);
            images.render_media(frame, &key, value, centered, frame_index);
        }
        Some(Loadable::Loading { .. }) | Some(Loadable::Queued { .. }) => {
            frame.render_widget(
                Paragraph::new(format!("{} img", spinner(state)))
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(theme.fg_dim).bg(bg)),
                Rect::new(area.x, area.y + area.height / 2, area.width, 1),
            );
        }
        Some(Loadable::Failed { .. }) => {
            frame.render_widget(
                Paragraph::new("▧")
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(theme.muted_border).bg(bg)),
                Rect::new(area.x, area.y + area.height / 2, area.width, 1),
            );
        }
        _ => {
            frame.render_widget(
                Paragraph::new("▧")
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(theme.muted_border).bg(bg)),
                Rect::new(area.x, area.y + area.height / 2, area.width, 1),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_feed_compact_card(
    frame: &mut Frame<'_>,
    state: &AppState,
    item: &crate::core::FeedItem,
    full_rect: Rect,
    visible_area: Rect,
    selected: bool,
    theme: AppTheme,
    images: &mut ImageRenderer,
) {
    let draw_rect = full_rect.intersection(visible_area);
    if draw_rect.is_empty() {
        return;
    }
    let bg = theme.bg;
    let fg = if selected { theme.fg_bright } else { theme.fg };
    let dim = theme.fg_dim;
    frame.render_widget(Block::default().style(Style::default().bg(bg)), draw_rect);

    // Layout: text left, thumbnail right.
    let thumb_w = 12u16
        .min(full_rect.width.saturating_sub(20) / 3)
        .max(8)
        .min(full_rect.width.saturating_sub(18));
    let gap = 1u16;
    let text_w = full_rect.width.saturating_sub(thumb_w + gap + 3);
    let text_x = full_rect.x + 3;
    let thumb_x = full_rect.x + full_rect.width.saturating_sub(thumb_w + 1);

    let marker = if selected { " ▸ " } else { "   " };
    let marker_rect = Rect::new(full_rect.x, full_rect.y, 3.min(full_rect.width), 1);
    let r = marker_rect.intersection(visible_area);
    if !r.is_empty() {
        frame.render_widget(
            Paragraph::new(marker).style(
                Style::default()
                    .fg(if selected { fg } else { theme.accent })
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            r,
        );
    }

    let lines = [
        (
            truncate(
                &crate::core::text::display_text(&item.title),
                text_w.saturating_sub(1) as usize,
            ),
            Style::default().fg(fg).bg(bg).add_modifier(if selected {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
        ),
        (
            truncate(
                &item.extract.replace('\n', " "),
                text_w.saturating_sub(1) as usize,
            ),
            Style::default().fg(dim).bg(bg),
        ),
        (
            truncate(item.subtitle.as_str(), text_w.saturating_sub(1) as usize),
            Style::default()
                .fg(if selected { fg } else { theme.secondary_accent })
                .bg(bg),
        ),
    ];

    for (i, (text, style)) in lines.iter().enumerate() {
        let y = full_rect.y + i as u16;
        if y >= full_rect.bottom() {
            break;
        }
        let row = Rect::new(text_x, y, text_w, 1);
        let r = row.intersection(visible_area);
        if !r.is_empty() {
            frame.render_widget(Paragraph::new(text.clone()).style(*style), r);
        }
    }

    let thumb_rect = Rect::new(thumb_x, full_rect.y, thumb_w, full_rect.height.min(4));
    let visible_thumb = thumb_rect.intersection(visible_area);
    if visible_thumb == thumb_rect {
        draw_feed_thumbnail(frame, state, item, thumb_rect, theme, images, selected);
    } else if !visible_thumb.is_empty() {
        frame.render_widget(
            Block::default().style(Style::default().bg(bg)),
            visible_thumb,
        );
    }

    if selected && full_rect.width > 1 {
        let border_rect =
            Rect::new(full_rect.x, full_rect.y, 1, full_rect.height).intersection(visible_area);
        for y in border_rect.y..border_rect.bottom() {
            frame.render_widget(
                Paragraph::new("▍").style(Style::default().fg(theme.accent).bg(theme.bg)),
                Rect::new(full_rect.x, y, 1, 1),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_feed_hero_card(
    frame: &mut Frame<'_>,
    state: &AppState,
    item: &crate::core::FeedItem,
    full_rect: Rect,
    visible_area: Rect,
    selected: bool,
    theme: AppTheme,
    images: &mut ImageRenderer,
) {
    let draw_rect = full_rect.intersection(visible_area);
    if draw_rect.is_empty() {
        return;
    }
    let bg = theme.pane_bg;
    let fg = if selected { theme.fg_bright } else { theme.fg };
    let dim = theme.fg_dim;
    let border_fg = theme.muted_border;

    frame.render_widget(Block::default().style(Style::default().bg(bg)), draw_rect);

    let fully_visible = draw_rect == full_rect;
    let border_rect = Rect::new(
        full_rect.x + 1,
        full_rect.y,
        full_rect.width.saturating_sub(2),
        full_rect.height,
    );

    if fully_visible {
        frame.render_widget(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border_fg).bg(bg))
                .style(Style::default().bg(bg)),
            border_rect,
        );
    }

    let inner = if fully_visible {
        Rect::new(
            border_rect.x + 1,
            border_rect.y + 1,
            border_rect.width.saturating_sub(2),
            border_rect.height.saturating_sub(2),
        )
    } else {
        Rect::new(
            full_rect.x + 2,
            full_rect.y,
            full_rect.width.saturating_sub(4),
            full_rect.height,
        )
    };
    if inner.width < 8 || inner.height < 3 {
        return;
    }

    let text_h = 3u16.min(inner.height.saturating_sub(2));
    let image_h = inner.height.saturating_sub(text_h);
    let image_rect = Rect::new(inner.x, inner.y, inner.width, image_h);
    let text_rect = Rect::new(inner.x, inner.y + image_h, inner.width, text_h);

    if fully_visible && image_h >= 2 {
        draw_feed_thumbnail(frame, state, item, image_rect, theme, images, selected);
    }

    let visible_text = text_rect.intersection(visible_area);
    if !visible_text.is_empty() {
        frame.render_widget(
            Block::default().style(Style::default().bg(bg)),
            visible_text,
        );
    }

    let title_line = truncate(
        &crate::core::text::display_text(&item.title),
        inner.width.saturating_sub(1) as usize,
    );
    let extract_line = truncate(
        &item.extract.replace('\n', " "),
        inner.width.saturating_sub(1) as usize,
    );
    let meta_line = if item.subtitle.is_empty() {
        "Photo of the day".to_string()
    } else {
        item.subtitle.clone()
    };
    let meta_line = truncate(&meta_line, inner.width.saturating_sub(1) as usize);

    let text_lines = [
        (
            title_line,
            Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
        ),
        (extract_line, Style::default().fg(dim).bg(bg)),
        (
            meta_line,
            Style::default()
                .fg(if selected { fg } else { theme.secondary_accent })
                .bg(bg),
        ),
    ];
    for (i, (text, style)) in text_lines.iter().enumerate() {
        let y = text_rect.y + i as u16;
        if y >= text_rect.bottom() || y < visible_area.y || y >= visible_area.bottom() {
            continue;
        }
        frame.render_widget(
            Paragraph::new(text.clone()).style(*style),
            Rect::new(text_rect.x, y, text_rect.width, 1),
        );
    }

    if selected && full_rect.width > 1 {
        let border_rect =
            Rect::new(full_rect.x, full_rect.y, 1, full_rect.height).intersection(visible_area);
        for y in border_rect.y..border_rect.bottom() {
            frame.render_widget(
                Paragraph::new("▍").style(Style::default().fg(theme.accent).bg(bg)),
                Rect::new(full_rect.x, y, 1, 1),
            );
        }
    }
}

fn draw_feed_preview(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    feed: &Feed,
    theme: AppTheme,
    images: &mut ImageRenderer,
) {
    frame.render_widget(pane(theme), area);
    let Some(section) = feed.sections.get(state.feed_section) else {
        return;
    };
    let Some(item) = section.items.get(state.feed_item) else {
        return;
    };
    frame.render_widget(pane(theme).title(" preview "), area);
    let inner = Rect::new(
        area.x + 2,
        area.y + 1,
        area.width.saturating_sub(4),
        area.height.saturating_sub(2),
    );
    if inner.height < 2 {
        return;
    }

    // Thumbnail column on the right when there is room and the image is ready.
    let mut text_area = inner;
    if let Some(url) = &item.thumbnail
        && inner.width >= 46
        && inner.height >= 4
    {
        let key = MediaSpec::new(url.clone(), MediaKind::Image).key();
        if let Some(Loadable::Ready { value, .. }) = state.images.get(&key) {
            let image_width = 18u16.min(inner.width / 3).max(10);
            let image_area = Rect::new(
                inner.right().saturating_sub(image_width),
                inner.y,
                image_width,
                inner.height,
            );
            let frame_index = value.frame_at(Duration::from_millis(state.tick * 40)).0;
            let (iw, ih) = value
                .frames
                .first()
                .map(|f| (f.width(), f.height()))
                .unwrap_or((100, 75));
            let centered = crate::render::images::ImageRenderer::fit_centered(image_area, iw, ih);
            images.render_media(frame, &key, value, centered, frame_index);
            text_area = Rect::new(
                inner.x,
                inner.y,
                inner.width.saturating_sub(image_width + 2),
                inner.height,
            );
        }
    }

    let mut y = text_area.y;
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                section.kind.title().to_uppercase(),
                Style::default()
                    .fg(theme.secondary_accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if item.subtitle.is_empty() {
                    String::new()
                } else {
                    format!("   {}", item.subtitle)
                },
                Style::default().fg(theme.fg_dim),
            ),
        ])),
        Rect::new(text_area.x, y, text_area.width, 1),
    );
    y += 1;
    frame.render_widget(
        Paragraph::new(crate::core::text::display_text(&item.title))
            .style(section_style(theme))
            .wrap(Wrap { trim: true }),
        Rect::new(
            text_area.x,
            y,
            text_area.width,
            2.min(text_area.bottom().saturating_sub(y)),
        ),
    );
    y += 2;
    if y < text_area.bottom() {
        frame.render_widget(
            Paragraph::new(item.extract.clone())
                .style(Style::default().fg(theme.fg_dim))
                .wrap(Wrap { trim: true }),
            Rect::new(
                text_area.x,
                y,
                text_area.width,
                text_area.bottom().saturating_sub(y),
            ),
        );
    }
}

fn draw_article(
    frame: &mut Frame<'_>,
    state: &mut AppState,
    area: Rect,
    theme: AppTheme,
    images: &mut ImageRenderer,
    regions: &mut Vec<HitRegion>,
) {
    let Some(tab) = state.active_tab() else {
        empty_state(
            frame,
            area,
            theme,
            "No article open",
            "Search or pick a story from Home.",
        );
        return;
    };
    let layout = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(2),
        Constraint::Min(3),
    ])
    .split(area);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                if tab.bookmarked { "★ " } else { "  " },
                Style::default().fg(theme.warning),
            ),
            Span::styled(
                crate::core::text::display_text(&tab.title),
                Style::default()
                    .fg(theme.fg_bright)
                    .add_modifier(Modifier::BOLD),
            ),
        ]))
        .wrap(Wrap { trim: true })
        .style(Style::default().bg(theme.bg)),
        layout[0],
    );
    let source = tab.article.source().and_then(|source| match source {
        Source::Network => None,
        Source::Cache => Some("cached"),
        Source::Prefetch => Some("prefetched"),
        Source::Local => Some("local"),
    });

    let scrolled = tab.scroll > 0;
    if scrolled {
        let text = if tab.heading_text.is_empty() {
            crate::core::text::display_text(&tab.title)
        } else {
            crate::core::text::display_text(&tab.heading_text)
        };
        let prev = tab.heading_prev.clone();
        let anim_tick = tab.heading_anim_tick;
        let dir = tab.heading_anim_dir;
        let tick = state.tick;
        let anim_dur = 6u64;
        let progress = if anim_tick == 0 {
            anim_dur
        } else {
            tick.saturating_sub(anim_tick).min(anim_dur)
        };
        let animating = progress < anim_dur && !prev.is_empty() && prev != text && dir != 0;

        let line_area = layout[1];
        frame.render_widget(
            Paragraph::new("").style(Style::default().bg(theme.bg)),
            line_area,
        );

        let draw_heading_at = |frame: &mut Frame<'_>, txt: &str, y_offset: i16| {
            let y = if y_offset < 0 {
                line_area.y.saturating_sub((-y_offset) as u16)
            } else {
                line_area.y.saturating_add(y_offset as u16)
            };
            if y < line_area.y || y >= line_area.bottom() {
                return;
            }
            let max_w = line_area.width.saturating_sub(6) as usize;
            let shown = truncate(txt, max_w);
            let styled = Line::from(vec![
                Span::styled("  ", Style::default().bg(theme.bg)),
                Span::styled("▍ ", Style::default().fg(theme.accent).bg(theme.bg)),
                Span::styled(
                    shown,
                    Style::default()
                        .fg(theme.fg_bright)
                        .bg(theme.bg)
                        .add_modifier(Modifier::BOLD),
                ),
            ]);
            frame.render_widget(
                Paragraph::new(styled).style(Style::default().bg(theme.bg)),
                Rect::new(line_area.x, y, line_area.width, 1),
            );
        };
        if animating {
            let mid = anim_dur / 2;
            if dir > 0 {
                if progress < mid {
                    draw_heading_at(frame, &prev, 0);
                    draw_heading_at(frame, &text, 1);
                } else {
                    draw_heading_at(frame, &text, 0);
                }
            } else {
                if progress < mid {
                    draw_heading_at(frame, &prev, 0);
                    draw_heading_at(frame, &text, -1);
                } else {
                    draw_heading_at(frame, &text, 0);
                }
            }
        } else {
            draw_heading_at(frame, &text, 0);
        }
    } else {
        let mut meta = Vec::new();
        let summary_w = if source.is_some() { 22 } else { 4 };
        let summary_text = truncate(
            &tab.summary,
            layout[1].width.saturating_sub(summary_w) as usize,
        );
        if !summary_text.is_empty() {
            meta.push(Span::styled(
                summary_text,
                Style::default().fg(theme.fg_dim),
            ));
        }
        if let Some(source) = source {
            if !meta.is_empty() {
                meta.push(Span::styled("  · ", Style::default().fg(theme.fg_dim)));
            }
            meta.push(Span::styled(
                source,
                Style::default().fg(theme.secondary_accent),
            ));
        }
        frame.render_widget(
            Paragraph::new(Line::from(meta))
                .wrap(Wrap { trim: true })
                .style(Style::default().bg(theme.bg)),
            layout[1],
        );
    }

    if draw_load_state(frame, state, layout[2], &tab.article, &tab.title) {
        return;
    }
    let Some(doc) = tab.doc.as_ref() else {
        empty_state(
            frame,
            layout[2],
            theme,
            "Laying out the article…",
            "Large pages are wrapped off the UI thread on the next frame.",
        );
        return;
    };
    let full_body = layout[2];
    let show_sidebar = state.show_toc_sidebar && full_body.width >= 110 && !state.zen_mode;
    let (body, sidebar) = if show_sidebar {
        let chunks =
            Layout::horizontal([Constraint::Min(40), Constraint::Length(30)]).split(full_body);
        (chunks[0], Some(chunks[1]))
    } else {
        (full_body, None)
    };
    let scroll = tab.scroll as usize;
    let cursor_line = tab.cursor_line;
    let sel_range = tab
        .visual_anchor
        .map(|a| (a.min(cursor_line), a.max(cursor_line)));
    let focused_link = state.link_cursor.and_then(|i| doc.links.get(i).cloned());
    let zen_lines = if state.zen_mode {
        state.zen_lines.max(1).min(body.height.max(1))
    } else {
        body.height.max(1)
    };
    let content_rect = Rect::new(body.x, body.y, body.width, zen_lines);
    let zen_focus = if state.zen_mode {
        Some(content_rect)
    } else {
        None
    };
    let visible = doc
        .lines
        .iter()
        .enumerate()
        .skip(scroll)
        .take(zen_lines as usize)
        .map(|(idx, line)| {
            let mut line = line.clone();
            let in_sel = sel_range
                .map(|(a, b)| idx >= a && idx <= b)
                .unwrap_or(false);
            if in_sel {
                let bg = theme.selection_bg;
                let fg = theme.selection_fg;
                line.spans = line
                    .spans
                    .into_iter()
                    .map(|span| Span::styled(span.content, span.style.bg(bg).fg(fg)))
                    .collect();
                if line.spans.is_empty() {
                    line.spans
                        .push(Span::styled(" ", Style::default().bg(bg).fg(fg)));
                }
            }
            line
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(Text::from(visible)).style(Style::default().bg(theme.bg).fg(theme.fg)),
        content_rect,
    );
    let x_offset = content_rect.x.saturating_add(2);
    // Block cursor: placed at first link in the cursor line (focused link highlight below),
    // or as a left-margin indicator when the line has no links.
    if cursor_line >= scroll && cursor_line < scroll + content_rect.height as usize {
        let cy = content_rect.y + (cursor_line - scroll) as u16;
        let has_link = focused_link
            .as_ref()
            .map(|l| l.line == cursor_line)
            .unwrap_or(false);
        if !has_link
            && content_rect.x < content_rect.right()
            && let Some(cell) = frame.buffer_mut().cell_mut((content_rect.x, cy))
        {
            let in_sel = sel_range
                .map(|(a, b)| cursor_line >= a && cursor_line <= b)
                .unwrap_or(false);
            let bg = if in_sel { theme.elevated_bg } else { theme.bg };
            let fg = theme.accent;
            cell.set_symbol("▌")
                .set_style(Style::default().fg(fg).bg(bg));
        }
    }
    for link in doc.links.iter() {
        if link.line < scroll || link.line >= scroll + content_rect.height as usize {
            continue;
        }
        let y = content_rect.y + (link.line - scroll) as u16;
        let start = x_offset.saturating_add(link.start);
        let end = x_offset.saturating_add(link.end);
        if start >= content_rect.right() {
            continue;
        }
        let width = end.saturating_sub(start).max(1);
        let underlined = state
            .hover
            .as_ref()
            .map(|hover| hover.target == link.target)
            .unwrap_or(false);
        let focused = state
            .link_cursor
            .and_then(|i| doc.links.get(i))
            .is_some_and(|l| {
                l.line == link.line
                    && l.start == link.start
                    && l.end == link.end
                    && l.target == link.target
            });
        if underlined || focused {
            let in_sel = sel_range
                .map(|(a, b)| cursor_line >= a && cursor_line <= b)
                .unwrap_or(false);
            let style = if focused {
                // Keep cursor visibly distinct from visual selection.
                Style::default()
                    .fg(theme.bg)
                    .bg(theme.accent)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else if in_sel {
                Style::default()
                    .fg(theme.selection_fg)
                    .bg(theme.selection_bg)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                Style::default()
                    .fg(theme.fg_bright)
                    .bg(theme.elevated_bg)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            };
            for x in start..(start + width).min(content_rect.right()) {
                if let Some(cell) = frame.buffer_mut().cell_mut((x, y)) {
                    cell.set_style(style);
                }
            }
        }
        hit(
            regions,
            Rect::new(
                start,
                y,
                width.min(content_rect.right().saturating_sub(start)),
                1,
            ),
            HitAction::ArticleLink(link.target.clone()),
            2,
        );
    }
    let view_top = scroll;
    let view_bottom = scroll.saturating_add(content_rect.height as usize);
    let images_on = state.images_enabled();
    for placement in doc.media.iter() {
        let p_top = placement.line;
        let p_bottom = placement.line.saturating_add(placement.height as usize);
        // Reveal/grow: render once the image top enters the viewport; visible
        // height increases as you scroll (responsive). Skip when top is above.
        if p_top >= view_bottom || p_bottom <= view_top || p_top < view_top {
            continue;
        }
        let full_w = content_rect.width.saturating_sub(4);
        let full_area = Rect::new(
            content_rect.x + 2,
            content_rect.y + (p_top - view_top) as u16,
            full_w,
            placement.height,
        );
        let visible_h = p_bottom
            .min(view_bottom)
            .saturating_sub(p_top.max(view_top)) as u16;
        let visible_h = visible_h.min(content_rect.bottom().saturating_sub(full_area.y));
        if visible_h < 2 || full_area.y >= content_rect.bottom() {
            continue;
        }
        let draw_area = Rect::new(full_area.x, full_area.y, full_area.width, visible_h);
        hit(
            regions,
            draw_area,
            HitAction::ArticleMedia(placement.key.clone()),
            2,
        );

        if !images_on {
            continue;
        }

        let loaded = if placement.kind == MediaKind::Math {
            state.math_images.get(&placement.key)
        } else {
            state.images.get(&placement.key)
        };
        match loaded {
            Some(Loadable::Ready { value, .. }) => {
                let frame_index = value.frame_at(Duration::from_millis(state.tick * 40)).0;
                let (iw, ih) = value
                    .frames
                    .first()
                    .map(|f| (f.width(), f.height()))
                    .unwrap_or((100, 75));
                // Center within the stable full slot (current terminal width),
                // encode at a quantized stable size to avoid resize thrash, and
                // draw the visible/growing intersection (reveal behavior).
                let centered =
                    crate::render::images::ImageRenderer::fit_centered(full_area, iw, ih);
                let vis_draw = centered.intersection(body);
                if vis_draw.width >= 2 && vis_draw.height >= 2 {
                    // Quantize encode height (4-row steps) to limit cache churn
                    // while the image grows on reveal; stable once fully visible.
                    let step = 4u16;
                    let full_h = centered
                        .height
                        .min(body.bottom().saturating_sub(vis_draw.y));
                    let enc_h = if vis_draw.height >= full_h.saturating_sub(1) {
                        full_h.max(2)
                    } else {
                        vis_draw
                            .height
                            .div_ceil(step)
                            .saturating_mul(step)
                            .clamp(2, full_h.max(2))
                    };
                    let encode = Rect::new(vis_draw.x, vis_draw.y, vis_draw.width, enc_h);
                    let draw = Rect::new(
                        vis_draw.x,
                        vis_draw.y,
                        vis_draw.width,
                        vis_draw.height.min(enc_h),
                    );
                    images.render_media_reveal(
                        frame,
                        &placement.key,
                        value,
                        draw,
                        encode,
                        frame_index,
                    );
                }
            }
            Some(Loadable::Failed { error, .. }) => {
                frame.render_widget(
                    Paragraph::new(format!("⚠ {} · {}", placement.alt, error.message))
                        .style(Style::default().fg(theme.error).bg(theme.elevated_bg))
                        .wrap(Wrap { trim: true }),
                    draw_area,
                );
            }
            Some(Loadable::Loading { .. }) | Some(Loadable::Queued { .. }) => {
                frame.render_widget(
                    Paragraph::new(format!("{} rendering {}", spinner(state), placement.alt))
                        .alignment(Alignment::Center)
                        .style(Style::default().fg(theme.fg_dim).bg(theme.elevated_bg)),
                    draw_area,
                );
            }
            _ => {
                frame.render_widget(
                    Paragraph::new(format!("▧ {}", placement.alt))
                        .alignment(Alignment::Center)
                        .style(Style::default().fg(theme.fg_dim).bg(theme.elevated_bg)),
                    draw_area,
                );
            }
        }
    }
    // In-page search highlights: paint matches onto the rendered buffer after
    // the document has been drawn.
    if let Some(finder) = &state.finder {
        let top = scroll;
        let bottom = top + body.height as usize;
        let x_offset = body.x.saturating_add(2);
        let query = finder.input.text();
        for (index, line) in doc.lines.iter().enumerate() {
            if index < top || index >= bottom {
                continue;
            }
            if !finder.matches.contains(&index) {
                continue;
            }
            let y = body.y + (index - top) as u16;
            let active = finder.matches.get(finder.current) == Some(&index);
            let line_text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            highlight_matches(
                frame.buffer_mut(),
                y,
                x_offset,
                &line_text,
                &query,
                active,
                theme,
                body,
            );
        }
        draw_finder_bar(frame, state, body, theme);
    }
    draw_scrollbar(frame, body, theme, tab.scroll, doc.total_height());
    if let Some(sidebar) = sidebar {
        draw_article_sidebar(frame, state, doc, sidebar, theme);
    }
    state.zen_focus = zen_focus;
}

/// Paint every occurrence of the query on a line with the finder highlight.
#[allow(clippy::too_many_arguments)]
fn highlight_matches(
    buffer: &mut ratatui::buffer::Buffer,
    line_y: u16,
    x_offset: u16,
    line_text: &str,
    query: &str,
    active: bool,
    theme: AppTheme,
    body: Rect,
) {
    if query.is_empty() || line_y < body.y || line_y >= body.bottom() {
        return;
    }
    let chars: Vec<char> = line_text.chars().collect();
    let query_chars: Vec<char> = query.to_lowercase().chars().collect();
    if chars.len() < query_chars.len() {
        return;
    }
    let style = if active {
        Style::default()
            .fg(theme.selection_fg)
            .bg(theme.selection_bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.bg).bg(theme.warning)
    };
    let mut i = 0usize;
    while i + query_chars.len() <= chars.len() {
        let matched = chars[i..i + query_chars.len()]
            .iter()
            .enumerate()
            .all(|(j, ch)| ch.to_lowercase().next() == Some(query_chars[j]));
        if matched {
            // Compute the cell columns that cover chars[i..i+len).
            let mut used = 0u16;
            for (index, ch) in chars.iter().enumerate() {
                let width = unicode_width::UnicodeWidthChar::width(*ch).unwrap_or(0) as u16;
                if index >= i && index < i + query_chars.len() {
                    for dx in 0..width {
                        let x = x_offset + used + dx;
                        if x < body.right()
                            && let Some(cell) = buffer.cell_mut((x, line_y))
                        {
                            cell.set_style(style);
                        }
                    }
                }
                used = used.saturating_add(width);
            }
            i += query_chars.len();
        } else {
            i += 1;
        }
    }
}

/// Floating in-page search bar at the top of the article body.
fn draw_finder_bar(frame: &mut Frame<'_>, state: &AppState, body: Rect, theme: AppTheme) {
    let Some(finder) = &state.finder else {
        return;
    };
    let preview = finder
        .matches
        .get(finder.current)
        .and_then(|&line| {
            state
                .active_tab()
                .and_then(|tab| tab.doc.as_ref())
                .and_then(|doc| doc.lines.get(line))
                .map(|l| {
                    let text: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
                    let text = text.trim().replace('\t', " ");
                    truncate(&text, 120)
                })
        })
        .filter(|s| !s.trim().is_empty());

    let has_preview = preview.is_some();
    let width = 60u16
        .clamp(36, body.width.saturating_sub(2))
        .min(body.width);
    if width < 36 {
        return;
    }
    let height = if has_preview { 4 } else { 3 };
    let bar = Rect::new(
        body.x + body.width.saturating_sub(width) / 2,
        body.y + 1,
        width,
        height.min(body.height.saturating_sub(2).max(3)),
    );
    frame.render_widget(Clear, bar);
    let query = truncate(
        &finder.input.display_with_cursor(),
        bar.width.saturating_sub(4) as usize,
    );
    frame.render_widget(
        Block::default()
            .borders(Borders::NONE)
            .title(Span::styled(
                format!(
                    " find · {}/{} ",
                    if finder.matches.is_empty() {
                        0
                    } else {
                        finder.current + 1
                    },
                    finder.matches.len()
                ),
                Style::default()
                    .fg(theme.fg_bright)
                    .add_modifier(Modifier::BOLD),
            ))
            .style(Style::default().bg(theme.picker_bg).fg(theme.fg)),
        bar,
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(" {query}"),
            Style::default().fg(theme.fg_bright).bg(theme.elevated_bg),
        )))
        .style(Style::default().bg(theme.elevated_bg).fg(theme.fg)),
        Rect::new(bar.x + 1, bar.y + 1, bar.width.saturating_sub(2), 1),
    );
    if let Some(preview) = preview
        && bar.height >= 4
    {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(
                    " {}",
                    truncate(&preview, bar.width.saturating_sub(3) as usize)
                ),
                Style::default().fg(theme.fg_dim).bg(theme.picker_bg),
            )))
            .style(Style::default().bg(theme.picker_bg)),
            Rect::new(bar.x + 1, bar.y + 2, bar.width.saturating_sub(2), 1),
        );
    }
}

fn draw_article_sidebar(
    frame: &mut Frame<'_>,
    state: &AppState,
    doc: &crate::render::layout::ArticleDoc,
    area: Rect,
    theme: AppTheme,
) {
    if area.width < 10 || area.height < 6 {
        return;
    }
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.pane_bg).fg(theme.fg)),
        area,
    );
    let inner = Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    let mut y = inner.y;

    // Table of contents
    if y < inner.bottom() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Contents",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ))),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 1;
    }
    let related_reserve = 5u16.min(inner.height / 3).max(3);
    let toc_bottom = inner.bottom().saturating_sub(related_reserve + 1);
    let max_toc = toc_bottom.saturating_sub(y) as usize;
    if doc.toc.is_empty() {
        if y < toc_bottom {
            frame.render_widget(
                Paragraph::new("No headings").style(Style::default().fg(theme.fg_dim)),
                Rect::new(inner.x, y, inner.width, 1),
            );
            y += 1;
        }
    } else {
        for entry in doc.toc.iter().take(max_toc) {
            if y >= toc_bottom {
                break;
            }
            let indent = "  ".repeat(entry.level.saturating_sub(1) as usize);
            let label = format!("{}{}", indent, entry.title);
            frame.render_widget(
                Paragraph::new(truncate(&label, inner.width as usize))
                    .style(Style::default().fg(theme.fg)),
                Rect::new(inner.x, y, inner.width, 1),
            );
            y += 1;
        }
    }
    let _ = y;

    // Related article
    let rel_y = inner.bottom().saturating_sub(related_reserve);
    if rel_y < inner.bottom() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Related",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ))),
            Rect::new(inner.x, rel_y, inner.width, 1),
        );
        let current = state
            .active_tab()
            .map(|t| t.title.to_lowercase())
            .unwrap_or_default();
        let related = doc.links.iter().find_map(|l| {
            if l.target.kind == LinkKind::Article && l.target.label.to_lowercase() != current {
                Some(l.target.label.clone())
            } else {
                None
            }
        });
        let text = if let Some(label) = related {
            format!(
                "{}  (Ctrl+g)",
                truncate(&label, inner.width.saturating_sub(11) as usize)
            )
        } else {
            "No related article".to_string()
        };
        let style = if text.starts_with("No ") {
            Style::default().fg(theme.fg_dim)
        } else {
            Style::default().fg(theme.secondary_accent)
        };
        frame.render_widget(
            Paragraph::new(text.clone())
                .style(style)
                .wrap(Wrap { trim: true }),
            Rect::new(
                inner.x,
                rel_y + 1,
                inner.width,
                related_reserve.saturating_sub(1),
            ),
        );
    }
}

fn draw_scrollbar(frame: &mut Frame<'_>, area: Rect, theme: AppTheme, offset: u16, total: u16) {
    if total <= area.height || area.height < 3 {
        return;
    }
    let x = area.right().saturating_sub(1);
    let thumb = ((area.height as u32 * area.height as u32) / total as u32).max(1) as u16;
    let start = (area.height as u32 * offset as u32 / total as u32) as u16;
    for index in 0..area.height {
        let ch = if index >= start && index < start + thumb {
            "▐"
        } else {
            " "
        };
        frame.render_widget(
            Paragraph::new(ch).style(Style::default().fg(theme.muted_border).bg(theme.bg)),
            Rect::new(x, area.y + index, 1, 1),
        );
    }
}

fn draw_bookmarks(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    regions: &mut Vec<HitRegion>,
) {
    if draw_load_state(frame, state, area, &state.bookmarks, "saved articles") {
        return;
    }
    let Some(items) = state.bookmarks.value() else {
        return;
    };
    if items.is_empty() {
        empty_state(
            frame,
            area,
            theme,
            "Nothing saved yet",
            "Open an article and press B (or click save) to keep it offline.",
        );
        return;
    }

    let (list_area, preview_area) = if area.width >= 90 {
        let split = Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
            .split(area);
        (split[0], Some(split[1]))
    } else if area.height >= 16 {
        let split = Layout::vertical([Constraint::Min(6), Constraint::Length(7)]).split(area);
        (split[0], Some(split[1]))
    } else {
        (area, None)
    };

    frame.render_widget(pane(theme).title(" Saved · offline forever "), list_area);
    let mut y = list_area.y + 1;
    for (index, item) in items.iter().enumerate() {
        if y >= list_area.bottom().saturating_sub(1) {
            break;
        }
        let selected = index == state.bookmark_index;
        let style = if selected {
            Style::default()
                .fg(theme.selection_fg)
                .bg(theme.selection_bg)
        } else {
            Style::default().fg(theme.fg).bg(theme.pane_bg)
        };
        let line = Line::from(vec![
            Span::styled(
                if selected { " ▸ " } else { "   " },
                if selected {
                    style
                } else {
                    style.fg(theme.accent)
                },
            ),
            Span::styled(
                truncate(&item.title, list_area.width.saturating_sub(18) as usize),
                style.add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  {}", relative_time(item.added_at)),
                Style::default()
                    .fg(if selected {
                        theme.selection_fg
                    } else {
                        theme.fg_dim
                    })
                    .bg(if selected {
                        theme.selection_bg
                    } else {
                        theme.pane_bg
                    }),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(line),
            Rect::new(list_area.x, y, list_area.width, 1),
        );
        hit(
            regions,
            Rect::new(list_area.x, y, list_area.width, 1),
            HitAction::BookmarkRow(index),
            2,
        );
        y += 2;
    }

    if let Some(preview_area) = preview_area {
        let title = items
            .get(state.bookmark_index.min(items.len().saturating_sub(1)))
            .map(|i| i.title.as_str())
            .unwrap_or("");
        draw_article_title_preview(frame, state, title, None, preview_area, theme, true);
    }
}

fn draw_history(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    regions: &mut Vec<HitRegion>,
) {
    if draw_load_state(frame, state, area, &state.history, "reading history") {
        return;
    }
    let Some(items) = state.history.value() else {
        return;
    };
    if items.is_empty() {
        empty_state(
            frame,
            area,
            theme,
            "No reading history yet",
            "Articles you open stay in the local history for quick return.",
        );
        return;
    }

    let (list_area, preview_area) = if area.width >= 90 {
        let split = Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
            .split(area);
        (split[0], Some(split[1]))
    } else if area.height >= 16 {
        let split = Layout::vertical([Constraint::Min(6), Constraint::Length(7)]).split(area);
        (split[0], Some(split[1]))
    } else {
        (area, None)
    };

    frame.render_widget(
        pane(theme).title(" History · most recent first "),
        list_area,
    );
    let mut y = list_area.y + 1;
    for (index, item) in items.iter().enumerate() {
        if y >= list_area.bottom().saturating_sub(1) {
            break;
        }
        let selected = index == state.history_index;
        let style = if selected {
            Style::default()
                .fg(theme.selection_fg)
                .bg(theme.selection_bg)
        } else {
            Style::default().fg(theme.fg).bg(theme.pane_bg)
        };
        let line = Line::from(vec![
            Span::styled(
                if selected { " ▸ " } else { "   " },
                if selected {
                    style
                } else {
                    style.fg(theme.accent)
                },
            ),
            Span::styled(
                truncate(&item.title, list_area.width.saturating_sub(24) as usize),
                style,
            ),
            Span::styled(
                format!("  {}× {}", item.visits, relative_time(item.visited_at)),
                Style::default()
                    .fg(if selected {
                        theme.selection_fg
                    } else {
                        theme.fg_dim
                    })
                    .bg(if selected {
                        theme.selection_bg
                    } else {
                        theme.pane_bg
                    }),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(line),
            Rect::new(list_area.x, y, list_area.width, 1),
        );
        hit(
            regions,
            Rect::new(list_area.x, y, list_area.width, 1),
            HitAction::HistoryRow(index),
            2,
        );
        y += 2;
    }

    if let Some(preview_area) = preview_area {
        let title = items
            .get(state.history_index.min(items.len().saturating_sub(1)))
            .map(|i| i.title.as_str())
            .unwrap_or("");
        draw_article_title_preview(frame, state, title, None, preview_area, theme, true);
    }
}

fn draw_lists(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    regions: &mut Vec<HitRegion>,
) {
    if draw_load_state(frame, state, area, &state.lists, "reading lists") {
        return;
    }
    let Some(lists) = state.lists.value() else {
        return;
    };
    frame.render_widget(
        pane(theme).title(" Reading lists · n new · D delete "),
        area,
    );
    if lists.is_empty() {
        empty_state(
            frame,
            area,
            theme,
            "Build your first reading list",
            "Press n or click the new-list button in search (ctrl+n).",
        );
        return;
    }
    for (y, (index, list)) in (area.y + 1..).zip(lists.iter().enumerate()) {
        if y >= area.bottom() {
            break;
        }
        let selected = index == state.list_index;
        let style = if selected {
            Style::default()
                .fg(theme.selection_fg)
                .bg(theme.selection_bg)
        } else {
            Style::default().fg(theme.fg).bg(theme.pane_bg)
        };
        let name_width = area.width.saturating_sub(18) as usize;
        let line = Line::from(vec![
            Span::styled(
                if selected { " ▸ " } else { "   " },
                if selected {
                    style
                } else {
                    style.fg(theme.accent)
                },
            ),
            Span::styled(
                truncate(&list.name, name_width),
                style.add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  {} items", list.item_count),
                Style::default()
                    .fg(if selected {
                        theme.selection_fg
                    } else {
                        theme.fg_dim
                    })
                    .bg(if selected {
                        theme.selection_bg
                    } else {
                        theme.pane_bg
                    }),
            ),
            Span::styled(
                "   [delete]",
                Style::default().fg(theme.error).bg(if selected {
                    theme.selection_bg
                } else {
                    theme.pane_bg
                }),
            ),
        ]);
        frame.render_widget(Paragraph::new(line), Rect::new(area.x, y, area.width, 1));
        hit(
            regions,
            Rect::new(area.x, y, area.width.saturating_sub(10), 1),
            HitAction::ListOpen(list.id),
            2,
        );
        hit(
            regions,
            Rect::new(area.x, y, area.width, 1),
            HitAction::ListRow(index),
            1,
        );
        hit(
            regions,
            Rect::new(area.right().saturating_sub(10), y, 10, 1),
            HitAction::ListDelete(list.id),
            3,
        );
    }
}

fn draw_list_detail(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    regions: &mut Vec<HitRegion>,
) {
    frame.render_widget(
        pane(theme).title(format!(" {} ", state.active_list_name())),
        area,
    );
    if state.active_list.is_none() {
        empty_state(
            frame,
            area,
            theme,
            "No list selected",
            "Select a reading list to see its results.",
        );
        return;
    }
    if draw_load_state(frame, state, area, &state.list_items, "reading list") {
        return;
    }
    let Some(items) = state.list_items.value() else {
        empty_state(
            frame,
            area,
            theme,
            "No list selected",
            "Select a reading list to see its results.",
        );
        return;
    };
    if items.is_empty() {
        empty_state(
            frame,
            area,
            theme,
            "This list is empty",
            "Open an article and add it to this list.",
        );
        return;
    }

    let inner = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    let (list_area, preview_area) = if inner.width >= 90 {
        let split = Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
            .split(inner);
        (split[0], Some(split[1]))
    } else if inner.height >= 14 {
        let split = Layout::vertical([Constraint::Min(6), Constraint::Length(7)]).split(inner);
        (split[0], Some(split[1]))
    } else {
        (inner, None)
    };

    for (y, (index, title)) in (list_area.y..).zip(items.iter().enumerate()) {
        if y >= list_area.bottom() {
            break;
        }
        let selected = index == state.list_item_index;
        let style = if selected {
            Style::default()
                .fg(theme.selection_fg)
                .bg(theme.selection_bg)
        } else {
            Style::default().fg(theme.fg).bg(theme.pane_bg)
        };
        let line = Line::from(vec![
            Span::styled(
                if selected { " ▸ " } else { "   " },
                if selected {
                    style
                } else {
                    style.fg(theme.accent)
                },
            ),
            Span::styled(
                truncate(title, list_area.width.saturating_sub(10) as usize),
                style,
            ),
            Span::styled(
                "  [remove]",
                Style::default().fg(theme.error).bg(if selected {
                    theme.selection_bg
                } else {
                    theme.pane_bg
                }),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(line),
            Rect::new(list_area.x, y, list_area.width, 1),
        );
        hit(
            regions,
            Rect::new(list_area.x, y, list_area.width.saturating_sub(10), 1),
            HitAction::ListItemRow(index),
            2,
        );
    }

    if let Some(preview_area) = preview_area {
        let title = items
            .get(state.list_item_index.min(items.len().saturating_sub(1)))
            .map(String::as_str)
            .unwrap_or("");
        draw_article_title_preview(frame, state, title, None, preview_area, theme, true);
    }
}

fn draw_loaded_media(
    frame: &mut Frame<'_>,
    state: &AppState,
    images: &mut ImageRenderer,
    area: Rect,
    theme: AppTheme,
    key: &str,
    math: bool,
) {
    let loaded = if math {
        state.math_images.get(key)
    } else {
        state.images.get(key)
    };
    match loaded {
        Some(Loadable::Ready { value, .. }) => {
            let index = value.frame_at(Duration::from_millis(state.tick * 40)).0;
            let (iw, ih) = value
                .frames
                .first()
                .map(|f| (f.width(), f.height()))
                .unwrap_or((100, 75));
            let centered = crate::render::images::ImageRenderer::fit_centered(area, iw, ih);
            images.render_media(frame, key, value, centered, index);
        }
        Some(Loadable::Failed { error, .. }) => {
            frame.render_widget(
                Paragraph::new(format!(
                    "⚠ {}\n\n{}",
                    error.message,
                    error.hint().unwrap_or("")
                ))
                .wrap(Wrap { trim: true })
                .style(Style::default().fg(theme.error).bg(theme.pane_bg)),
                area,
            );
        }
        Some(Loadable::Loading { .. }) | Some(Loadable::Queued { .. }) => {
            frame.render_widget(
                Paragraph::new(format!("{} loading media…", spinner(state)))
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(theme.fg_dim).bg(theme.elevated_bg)),
                area,
            );
        }
        _ => {
            frame.render_widget(
                Paragraph::new("Press enter to load this preview.")
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(theme.fg_dim).bg(theme.pane_bg)),
                area,
            );
        }
    }
}

fn draw_video(
    frame: &mut Frame<'_>,
    state: &AppState,
    images: &mut ImageRenderer,
    area: Rect,
    theme: AppTheme,
) {
    if let Some(frame_image) = &state.video.frame {
        images.render_rgba(frame, "video-preview", frame_image, area);
    } else {
        frame.render_widget(
            Paragraph::new(format!(
                "{} decoding {}…",
                spinner(state),
                if state.video.title.is_empty() {
                    "video frames"
                } else {
                    &state.video.title
                }
            ))
            .alignment(Alignment::Center)
            .style(Style::default().fg(theme.fg_dim).bg(theme.elevated_bg)),
            area,
        );
    }
    if area.height > 2 {
        let footer = format!(
            "{}  {}  ·  space play/pause",
            if state.video.playing { "▶" } else { "❚❚" },
            state.video.position_label()
        );
        frame.render_widget(
            Paragraph::new(footer).style(Style::default().fg(theme.secondary_accent).bg(theme.bg)),
            Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1),
        );
    }
}

fn draw_audio(frame: &mut Frame<'_>, state: &AppState, area: Rect, theme: AppTheme) {
    if let Some(error) = &state.audio.error {
        frame.render_widget(
            Paragraph::new(format!("⚠ audio\n\n{error}"))
                .wrap(Wrap { trim: true })
                .style(Style::default().fg(theme.error).bg(theme.pane_bg)),
            area,
        );
        return;
    }
    let Some(data) = &state.audio.data else {
        let label = if state.audio.status == crate::media::AudioStatus::Loading {
            format!(
                "{} decoding {}…",
                spinner(state),
                if state.audio.title.is_empty() {
                    "audio"
                } else {
                    &state.audio.title
                }
            )
        } else {
            "Press enter to load audio.".to_string()
        };
        frame.render_widget(
            Paragraph::new(label)
                .alignment(Alignment::Center)
                .style(Style::default().fg(theme.fg_dim)),
            area,
        );
        return;
    };
    let wave_height = area.height.saturating_sub(4).clamp(2, 12);
    draw_waveform(frame, area, theme, data, state.audio.position, wave_height);
    frame.render_widget(
        Paragraph::new(format!(
            " {}  {}  ·  space play/pause   +/− volume {:.0}%",
            if state.audio.status == crate::media::AudioStatus::Playing {
                "▶"
            } else {
                "❚❚"
            },
            state.audio.position_label(),
            state.audio.volume * 100.0
        ))
        .style(Style::default().fg(theme.secondary_accent).bg(theme.bg)),
        Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1),
    );
}

fn draw_waveform(
    frame: &mut Frame<'_>,
    area: Rect,
    theme: AppTheme,
    data: &crate::media::AudioData,
    position: f64,
    height: u16,
) {
    let bars = area.width.min(72) as usize;
    if bars == 0 || data.samples.is_empty() {
        return;
    }
    let channels = data.channels.max(1) as usize;
    let start = (position * data.sample_rate as f64) as usize * channels;
    let window = (data.samples.len() / bars).max(channels);
    let levels = (0..bars)
        .map(|bar| {
            let begin = start
                .saturating_add(bar.saturating_mul(window))
                .min(data.samples.len());
            let end = (begin + window).min(data.samples.len());
            if begin >= end {
                return 0.0;
            }
            let peak = data.samples[begin..end]
                .iter()
                .map(|sample| sample.abs())
                .fold(0.0f32, f32::max);
            peak.clamp(0.0, 1.0)
        })
        .collect::<Vec<_>>();
    let glyphs = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
    for bar in 0..bars {
        let level = (levels[bar] * height as f32).ceil() as u16;
        for row in 0..height {
            let filled = row < level;
            let ch = if filled {
                glyphs[((levels[bar] * 7.0).round() as usize).min(7)]
            } else {
                " "
            };
            frame.render_widget(
                Paragraph::new(ch).style(Style::default().fg(theme.accent).bg(theme.bg)),
                Rect::new(
                    area.x + bar as u16,
                    area.y + height.saturating_sub(row + 1),
                    1,
                    1,
                ),
            );
        }
    }
}

fn draw_picker_overlay(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    images: &mut ImageRenderer,
    regions: &mut Vec<HitRegion>,
) {
    let Some(picker) = state.picker.as_ref() else {
        return;
    };
    let element_mode = picker.mode == PickerMode::ArticleElements;
    let theme_mode = picker.mode == PickerMode::Theme;
    let saved_mode = picker.mode == PickerMode::Saved;
    let width = if element_mode {
        (area.width.saturating_mul(3) / 5)
            .clamp(44, 72)
            .min(area.width.saturating_sub(4))
    } else if theme_mode {
        (area.width.saturating_mul(2) / 3)
            .clamp(48, 72)
            .min(area.width.saturating_sub(4))
    } else if saved_mode {
        (area.width.saturating_mul(3) / 5)
            .clamp(48, 76)
            .min(area.width.saturating_sub(4))
    } else {
        (area.width.saturating_mul(3) / 5)
            .clamp(46, 72)
            .min(area.width.saturating_sub(4))
    };
    let height = (area.height.saturating_mul(3) / 4)
        .clamp(16, 30)
        .min(area.height.saturating_sub(4));
    let popup = centered(area, width, height);
    frame.render_widget(Clear, popup);

    // Borderless panel (gtm-style): title + "Esc" hint, padded, no border box.
    let esc_label = "  Esc  ";
    let tabbed_mode = element_mode || saved_mode;

    let mut block = Block::default()
        .padding(ratatui::widgets::Padding {
            left: 1,
            right: 1,
            top: 1,
            bottom: 1,
        })
        .style(Style::default().bg(theme.picker_bg).fg(theme.fg));
    if !tabbed_mode {
        block = block
            .title(Line::from(Span::styled(
                format!(" {} ", picker.mode.title()),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )))
            .title(
                Line::from(Span::styled(esc_label, Style::default().fg(theme.fg_dim)))
                    .right_aligned(),
            );
    }
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width < 10 || inner.height < 4 {
        return;
    }

    hit(
        regions,
        Rect::new(popup.right().saturating_sub(7), popup.y, 6, 1),
        HitAction::PickerClose,
        11,
    );

    let mut content_top = inner.y;

    // Tabbed pickers: tabs replace the title row, search sits below tabs.
    if element_mode {
        let mut spans = vec![Span::styled(" ", Style::default().bg(theme.picker_bg))];
        let mut x = inner.x + 1;
        for filter in ElementFilter::ALL {
            let active = filter == picker.element_filter;
            let label = format!("{} {} ", filter.icon(), filter.label());
            let w = label.width() as u16;
            spans.push(Span::styled(
                label,
                if active {
                    Style::default()
                        .fg(theme.selection_fg)
                        .bg(theme.selection_bg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg_dim).bg(theme.picker_bg)
                },
            ));
            spans.push(Span::styled(" ", Style::default().bg(theme.picker_bg)));
            if x + w <= inner.right() {
                hit(
                    regions,
                    Rect::new(x, content_top, w, 1),
                    HitAction::PickerElementFilter(filter),
                    13,
                );
            }
            x += w + 1;
        }
        // Keep an Esc hint on the tabs row since the title bar is removed.
        let hint_x = inner.right().saturating_sub(5);
        if hint_x > x {
            let pad = hint_x.saturating_sub(x) as usize;
            spans.push(Span::styled(
                " ".repeat(pad),
                Style::default().bg(theme.picker_bg),
            ));
            spans.push(Span::styled(
                "Esc",
                Style::default().fg(theme.fg_dim).bg(theme.picker_bg),
            ));
        }
        frame.render_widget(
            Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.picker_bg)),
            Rect::new(inner.x, content_top, inner.width, 1),
        );
        content_top += 1;
    } else if saved_mode {
        let mut spans = vec![Span::styled(" ", Style::default().bg(theme.picker_bg))];
        for filter in SavedFilter::ALL {
            let active = filter == picker.saved_filter;
            let label = format!("{} {} ", filter.icon(), filter.label());
            spans.push(Span::styled(
                label,
                if active {
                    Style::default()
                        .fg(theme.selection_fg)
                        .bg(theme.selection_bg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg_dim).bg(theme.picker_bg)
                },
            ));
            spans.push(Span::styled(" ", Style::default().bg(theme.picker_bg)));
        }
        let hint_x = inner.right().saturating_sub(5);
        let used: usize = spans
            .iter()
            .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
            .sum();
        let abs_used = inner.x as usize + used;
        if (hint_x as usize) > abs_used {
            spans.push(Span::styled(
                " ".repeat(hint_x as usize - abs_used),
                Style::default().bg(theme.picker_bg),
            ));
            spans.push(Span::styled(
                "Esc",
                Style::default().fg(theme.fg_dim).bg(theme.picker_bg),
            ));
        }
        frame.render_widget(
            Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.picker_bg)),
            Rect::new(inner.x, content_top, inner.width, 1),
        );
        content_top += 1;
    }

    // Search/filter line (below tabs for tabbed pickers).
    let input_y = content_top;
    let cursor = picker.input.display_with_cursor();
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" > ", Style::default().fg(theme.fg_dim)),
            Span::styled(cursor, Style::default().fg(theme.fg_bright)),
        ]))
        .style(Style::default().bg(theme.picker_bg)),
        Rect::new(inner.x, input_y, inner.width, 1),
    );
    content_top = input_y + 1;

    if picker.mode == PickerMode::AddToList
        && let Some(title) = &state.pending_list_add
        && content_top < inner.bottom()
    {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" Adding: ", Style::default().fg(theme.secondary_accent)),
                Span::styled(
                    truncate(title, inner.width.saturating_sub(10) as usize),
                    Style::default()
                        .fg(theme.fg_bright)
                        .add_modifier(Modifier::BOLD),
                ),
            ]))
            .style(Style::default().bg(theme.picker_bg)),
            Rect::new(inner.x, content_top, inner.width, 1),
        );
        content_top += 1;
    }

    if picker.mode == PickerMode::Lists
        && let Some((_, name)) = &picker.drilled_list
        && content_top < inner.bottom()
    {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" List: ", Style::default().fg(theme.secondary_accent)),
                Span::styled(
                    truncate(name, inner.width.saturating_sub(18) as usize),
                    Style::default()
                        .fg(theme.fg_bright)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "  (backspace to go back)",
                    Style::default().fg(theme.fg_dim),
                ),
            ]))
            .style(Style::default().bg(theme.picker_bg)),
            Rect::new(inner.x, content_top, inner.width, 1),
        );
        content_top += 1;
    }

    // Article outline: list on top + preview strip below.
    if element_mode {
        let preview_h: u16 = if inner.height >= 14 { 8 } else { 6 };
        let list_h = inner
            .bottom()
            .saturating_sub(content_top)
            .saturating_sub(preview_h);
        let list_area = Rect::new(inner.x, content_top, inner.width, list_h);
        let preview_area = Rect::new(
            inner.x,
            content_top.saturating_add(list_h),
            inner.width,
            preview_h.min(
                inner
                    .bottom()
                    .saturating_sub(content_top.saturating_add(list_h)),
            ),
        );
        draw_picker_rows(frame, state, picker, list_area, theme, regions, false);
        if preview_area.height >= 2 {
            draw_element_preview(frame, state, preview_area, theme, images);
        }
        return;
    }

    // Theme picker: gtm-style rows with swatches (2 lines per item).
    if theme_mode {
        let list_area = Rect::new(
            inner.x,
            content_top,
            inner.width,
            inner.bottom().saturating_sub(content_top),
        );
        draw_theme_picker_rows(frame, state, picker, list_area, theme, regions);
        return;
    }

    // Reading lists picker: list + cached cover-image collage preview.
    // When drilled down in Lists picker, show a simple list of articles.
    if matches!(picker.mode, PickerMode::Lists | PickerMode::AddToList) {
        let available_h = inner.bottom().saturating_sub(content_top);
        if picker.mode == PickerMode::Lists && picker.drilled_list.is_some() {
            let list_area = Rect::new(inner.x, content_top, inner.width, available_h);
            draw_picker_rows(frame, state, picker, list_area, theme, regions, true);
            return;
        }
        if inner.width >= 56 && available_h >= 8 {
            let preview_w = (inner.width * 2 / 5)
                .clamp(22, 34)
                .min(inner.width.saturating_sub(24));
            let list_w = inner.width.saturating_sub(preview_w);
            let list_area = Rect::new(inner.x, content_top, list_w, available_h);
            let preview_area = Rect::new(inner.x + list_w, content_top, preview_w, available_h);
            draw_picker_rows(frame, state, picker, list_area, theme, regions, true);
            draw_list_picker_preview(frame, state, preview_area, theme, images);
            return;
        }
        // fall through to generic if too narrow
    }

    // Saved/Search/History pickers: list with a bottom preview pane for selected article.
    if saved_mode || matches!(picker.mode, PickerMode::Search | PickerMode::History) {
        let available_h = inner.bottom().saturating_sub(content_top);
        let preview_h = if available_h >= 10 {
            6u16.min(available_h.saturating_sub(4))
        } else {
            0
        };
        let list_h = available_h.saturating_sub(preview_h);
        let list_area = Rect::new(inner.x, content_top, inner.width, list_h);
        draw_picker_rows(frame, state, picker, list_area, theme, regions, true);
        if preview_h > 0 {
            let preview_area = Rect::new(
                inner.x,
                content_top.saturating_add(list_h),
                inner.width,
                preview_h,
            );
            draw_saved_picker_preview(frame, state, picker, preview_area, theme);
        }
        return;
    }

    // Generic picker list.
    let list_area = Rect::new(
        inner.x,
        content_top,
        inner.width,
        inner.bottom().saturating_sub(content_top),
    );
    draw_picker_rows(frame, state, picker, list_area, theme, regions, true);
}

fn draw_picker_rows(
    frame: &mut Frame<'_>,
    _state: &AppState,
    picker: &crate::core::state::Picker,
    list_area: Rect,
    theme: AppTheme,
    regions: &mut Vec<HitRegion>,
    _show_hints: bool,
) {
    if list_area.height < 1 {
        return;
    }
    let visible = list_area.height as usize;
    let start = if picker.selected >= visible {
        picker.selected + 1 - visible
    } else {
        0
    };
    for (row, (index, entry)) in picker.entries.iter().enumerate().skip(start).enumerate() {
        let y = list_area.y.saturating_add(row as u16);
        if y >= list_area.bottom() {
            break;
        }
        let selected = index == picker.selected;
        let bg = if selected {
            theme.selection_bg
        } else {
            theme.picker_bg
        };
        let fg = if selected {
            theme.selection_fg
        } else {
            theme.fg
        };
        let prefix = if selected { " > " } else { "   " };
        let hint = if entry.hint.is_empty() {
            String::new()
        } else {
            format!(
                "  {}",
                truncate(&entry.hint, list_area.width.saturating_sub(24) as usize)
            )
        };
        let badge = if entry.local { " ↓" } else { "" };
        let label_max = list_area.width.saturating_sub(12) as usize;
        let label_text = truncate(&entry.label, label_max);
        let mut label_spans = Vec::new();
        if picker.mode == PickerMode::FindInArticle {
            let query = picker.input.text();
            if query.trim().is_empty() {
                label_spans.push(Span::styled(
                    label_text,
                    Style::default().fg(fg).bg(bg).add_modifier(if selected {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
                ));
            } else {
                let q_lower = query.to_lowercase();
                let q_chars: Vec<char> = q_lower.chars().collect();
                let chars: Vec<char> = label_text.chars().collect();
                let mut i = 0usize;
                let mut buf = String::new();
                let base = Style::default().fg(fg).bg(bg).add_modifier(if selected {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                });
                let hi = if selected {
                    Style::default()
                        .fg(theme.selection_bg)
                        .bg(theme.selection_fg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                        .fg(theme.bg)
                        .bg(theme.warning)
                        .add_modifier(Modifier::BOLD)
                };
                while i < chars.len() {
                    let is_match = i + q_chars.len() <= chars.len()
                        && chars[i..i + q_chars.len()]
                            .iter()
                            .enumerate()
                            .all(|(j, ch)| ch.to_lowercase().next() == Some(q_chars[j]));
                    if is_match {
                        if !buf.is_empty() {
                            label_spans.push(Span::styled(std::mem::take(&mut buf), base));
                        }
                        let matched: String = chars[i..i + q_chars.len()].iter().collect();
                        label_spans.push(Span::styled(matched, hi));
                        i += q_chars.len();
                    } else {
                        buf.push(chars[i]);
                        i += 1;
                    }
                }
                if !buf.is_empty() {
                    label_spans.push(Span::styled(buf, base));
                }
            }
        } else {
            label_spans.push(Span::styled(
                label_text,
                Style::default().fg(fg).bg(bg).add_modifier(if selected {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
            ));
        }
        let mut spans = vec![Span::styled(
            prefix,
            Style::default().fg(theme.accent).bg(bg),
        )];
        spans.extend(label_spans);
        spans.push(Span::styled(
            badge,
            Style::default().fg(theme.success).bg(bg),
        ));
        spans.push(Span::styled(
            hint,
            Style::default()
                .fg(if selected {
                    theme.selection_fg
                } else {
                    theme.fg_dim
                })
                .bg(bg),
        ));
        frame.render_widget(
            Paragraph::new(Line::from(spans)).style(Style::default().bg(bg)),
            Rect::new(list_area.x, y, list_area.width, 1),
        );
        hit(
            regions,
            Rect::new(list_area.x, y, list_area.width, 1),
            HitAction::PickerEntry(index),
            12,
        );
    }
}

fn draw_list_picker_preview(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    images: &mut ImageRenderer,
) {
    use crate::core::{Loadable, MediaKind, MediaSpec};
    let block = Block::default()
        .borders(Borders::NONE)
        .title(Line::from(Span::styled(
            " Preview ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )))
        .border_style(Style::default().fg(theme.muted_border))
        .style(Style::default().bg(theme.picker_bg));
    frame.render_widget(block, area);
    let inner = Rect::new(
        area.x + 2,
        area.y + 1,
        area.width.saturating_sub(3),
        area.height.saturating_sub(2),
    );
    if inner.width < 6 || inner.height < 4 {
        return;
    }

    match &state.list_picker_preview.items {
        Loadable::Idle => {
            frame.render_widget(
                Paragraph::new("Select a list").style(Style::default().fg(theme.fg_dim)),
                inner,
            );
        }
        Loadable::Loading { .. } | Loadable::Queued { .. } => {
            frame.render_widget(
                Paragraph::new(format!("{} loading…", spinner(state)))
                    .style(Style::default().fg(theme.fg_dim)),
                inner,
            );
        }
        Loadable::Failed { error, .. } => {
            frame.render_widget(
                Paragraph::new(format!("⚠ {}", error.message))
                    .wrap(Wrap { trim: true })
                    .style(Style::default().fg(theme.error)),
                inner,
            );
        }
        Loadable::Ready { value, .. } => {
            if value.is_empty() {
                frame.render_widget(
                    Paragraph::new("No articles in this list")
                        .style(Style::default().fg(theme.fg_dim)),
                    inner,
                );
                return;
            }
            // Grid collage from locally cached/decoded images when available.
            let cols: u16 = if inner.width >= 28 { 2 } else { 1 };
            let rows_visible: u16 = if inner.height >= 12 { 2 } else { 1 };
            let cell_w = inner.width / cols;
            let cell_h = inner.height / rows_visible;
            let max_items = (cols * rows_visible) as usize;
            let mut shown = 0usize;
            for (i, (title, thumb)) in value.iter().take(max_items).enumerate() {
                let col = (i as u16) % cols;
                let row = (i as u16) / cols;
                let is_last_col = col + 1 == cols;
                let is_last_row = row + 1 == rows_visible;
                let x = inner.x + col * cell_w;
                let y = inner.y + row * cell_h;
                let w = if is_last_col {
                    inner.width.saturating_sub(col * cell_w)
                } else {
                    cell_w
                };
                let h = if is_last_row {
                    inner.height.saturating_sub(row * cell_h)
                } else {
                    cell_h
                };
                let cell = Rect::new(x, y, w, h);
                if cell.width < 2 || cell.height < 2 {
                    continue;
                }
                let mut drew = false;
                if let Some(url) = thumb {
                    let key = MediaSpec::new(url.clone(), MediaKind::Image).key();
                    if let Some(Loadable::Ready { value: img, .. }) = state.images.get(&key) {
                        let frame_index = img.frame_at(Duration::from_millis(state.tick * 40)).0;
                        images.render_media(frame, &key, img, cell, frame_index);
                        drew = true;
                    }
                }
                if !drew {
                    frame.render_widget(
                        Block::default().style(Style::default().bg(theme.pane_bg)),
                        cell,
                    );
                    frame.render_widget(
                        Paragraph::new("▧")
                            .alignment(Alignment::Center)
                            .style(Style::default().fg(theme.muted_border)),
                        Rect::new(cell.x, cell.y + cell.height / 2, cell.width, 1),
                    );
                }
                let label = truncate(title, cell.width.saturating_sub(2) as usize);
                if !label.is_empty() && cell.height > 1 {
                    let label_area = Rect::new(cell.x, cell.bottom().saturating_sub(1), cell.width, 1);
                    frame.render_widget(
                        Paragraph::new(format!("{} ", label)).style(Style::default().fg(if drew {
                            theme.fg_bright
                        } else {
                            theme.fg_dim
                        }).bg(if drew { theme.picker_bg } else { theme.pane_bg })),
                        label_area,
                    );
                }
                shown += 1;
            }
            if value.len() > shown && inner.height > 0 {
                let more = format!("+{} more", value.len() - shown);
                let more_w = (more.chars().count() as u16 + 2).min(inner.width);
                let more_area = Rect::new(
                    inner.right().saturating_sub(more_w),
                    inner.bottom().saturating_sub(1),
                    more_w,
                    1,
                );
                frame.render_widget(
                    Paragraph::new(format!(" {} ", more))
                        .style(Style::default().fg(theme.fg_bright).bg(theme.elevated_bg)),
                    more_area,
                );
            }
        }
        _ => {
            frame.render_widget(
                Paragraph::new("No preview").style(Style::default().fg(theme.fg_dim)),
                inner,
            );
        }
    }
}

fn draw_theme_picker_rows(
    frame: &mut Frame<'_>,
    state: &AppState,
    picker: &crate::core::state::Picker,
    list_area: Rect,
    theme: AppTheme,
    regions: &mut Vec<HitRegion>,
) {
    if list_area.height < 2 {
        return;
    }
    // gtm-style: 2 lines per item (row + blank separator for swatch clarity).
    let item_h: u16 = 2;
    let visible = (list_area.height / item_h) as usize;
    let start = if picker.selected >= visible && visible > 0 {
        picker.selected + 1 - visible
    } else {
        0
    };
    let active_name = state.themes.get(state.theme_idx).map(|t| t.name.as_str());

    for (row, (index, entry)) in picker.entries.iter().enumerate().skip(start).enumerate() {
        if row >= visible {
            break;
        }
        let y = list_area.y.saturating_add(row as u16 * item_h);
        if y + 1 > list_area.bottom() {
            break;
        }
        let is_selected = index == picker.selected;
        let is_active = active_name == Some(entry.label.as_str());
        let prefix = if is_selected { " > " } else { "   " };
        let check = if is_active { " \u{2713}" } else { "" };
        let light_badge = if entry.hint.eq_ignore_ascii_case("light") {
            " \u{2600}"
        } else {
            ""
        };
        let name_part = format!("{prefix}{}{light_badge}", entry.label);

        let row_w = list_area.width as usize;
        // Look up palette for swatches.
        let pal = state
            .themes
            .iter()
            .find(|t| t.name == entry.label)
            .map(|t| t.theme)
            .unwrap_or(theme);
        let colors = [
            pal.bg,
            pal.fg,
            pal.accent,
            pal.secondary_accent,
            pal.tertiary_accent,
            pal.border,
        ];
        let swatch_run_w = colors.len() * 3; // "  " + " " per color
        let left_w = name_part.chars().count() + check.chars().count() + 1;
        let pad = row_w.saturating_sub(left_w + swatch_run_w + 1);

        let name_style = if is_selected {
            Style::default()
                .fg(theme.selection_fg)
                .bg(theme.selection_bg)
                .add_modifier(Modifier::BOLD)
        } else if is_active {
            Style::default().fg(theme.accent)
        } else {
            Style::default().fg(theme.fg)
        };
        let mut spans: Vec<Span> = vec![Span::styled(
            format!("{name_part}{:pad$}", "", pad = pad),
            name_style,
        )];
        for c in colors {
            spans.push(Span::styled("  ", Style::default().bg(c)));
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(
            check,
            Style::default().fg(if is_selected {
                theme.selection_fg
            } else {
                theme.success
            }),
        ));

        let row_bg = if is_selected {
            theme.selection_bg
        } else {
            theme.picker_bg
        };
        frame.render_widget(
            Paragraph::new(Line::from(spans)).style(Style::default().bg(row_bg)),
            Rect::new(list_area.x, y, list_area.width, 1),
        );
        // Blank separator line.
        frame.render_widget(
            Paragraph::new("").style(Style::default().bg(theme.picker_bg)),
            Rect::new(list_area.x, y + 1, list_area.width, 1),
        );
        hit(
            regions,
            Rect::new(list_area.x, y, list_area.width, item_h),
            HitAction::PickerEntry(index),
            12,
        );
    }
}

fn draw_article_title_preview(
    frame: &mut Frame<'_>,
    state: &AppState,
    title: &str,
    hint: Option<&str>,
    area: Rect,
    theme: AppTheme,
    with_block: bool,
) {
    if area.height < 1 || area.width < 6 {
        return;
    }
    let inner = if with_block {
        let block = Block::default()
            .borders(Borders::NONE)
            .title(Line::from(Span::styled(
                " Preview ",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )))
            .style(Style::default().bg(theme.pane_bg).fg(theme.fg));
        frame.render_widget(block, area);
        Rect::new(
            area.x.saturating_add(1),
            area.y.saturating_add(1),
            area.width.saturating_sub(2),
            area.height.saturating_sub(2),
        )
    } else {
        Rect::new(
            area.x.saturating_add(1),
            area.y.saturating_add(1),
            area.width.saturating_sub(2),
            area.height.saturating_sub(1),
        )
    };
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let cached = state
        .library
        .value()
        .and_then(|lib| lib.articles.iter().find(|a| a.title == title));
    let bookmarked = state
        .bookmarks
        .value()
        .map(|b| b.iter().any(|x| x.title == title))
        .unwrap_or(false);

    let mut y = inner.y;
    if y < inner.bottom() {
        frame.render_widget(
            Paragraph::new(truncate(title, inner.width as usize)).style(
                Style::default()
                    .fg(theme.fg_bright)
                    .add_modifier(Modifier::BOLD),
            ),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 1;
    }

    let mut meta_parts = Vec::new();
    if cached.is_some() {
        meta_parts.push("cached".to_string());
    }
    if bookmarked {
        meta_parts.push("saved".to_string());
    }
    if let Some(article) = cached {
        meta_parts.push(format!("{} B", article.size_bytes));
    }
    let meta = meta_parts.join(" · ");
    if !meta.is_empty() && y < inner.bottom() {
        frame.render_widget(
            Paragraph::new(meta).style(Style::default().fg(theme.secondary_accent)),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 1;
    }

    let summary = cached
        .map(|a| a.summary.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| hint.map(str::to_string).filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| {
            if bookmarked {
                "Saved article".to_string()
            } else {
                "No preview available".to_string()
            }
        });
    if y < inner.bottom() {
        frame.render_widget(
            Paragraph::new(summary)
                .wrap(Wrap { trim: true })
                .style(Style::default().fg(theme.fg_dim)),
            Rect::new(inner.x, y, inner.width, inner.bottom().saturating_sub(y)),
        );
    }
}

fn draw_saved_picker_preview(
    frame: &mut Frame<'_>,
    state: &AppState,
    picker: &crate::core::state::Picker,
    area: Rect,
    theme: AppTheme,
) {
    if area.height < 2 || area.width < 10 {
        return;
    }
    let block = Block::default()
        .borders(Borders::NONE)
        .border_style(Style::default().fg(theme.muted_border))
        .style(Style::default().bg(theme.picker_bg).fg(theme.fg));
    frame.render_widget(block, area);
    let inner = Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        area.height.saturating_sub(1),
    );
    if inner.height == 0 {
        return;
    }

    let Some(entry) = picker.entries.get(picker.selected) else {
        frame.render_widget(
            Paragraph::new("no selection").style(Style::default().fg(theme.fg_dim)),
            inner,
        );
        return;
    };
    let title = match &entry.action {
        crate::core::PickerAction::OpenArticle(t) => t.as_str(),
        _ => entry.label.as_str(),
    };

    draw_article_title_preview(
        frame,
        state,
        title,
        if entry.hint.trim().is_empty() {
            None
        } else {
            Some(entry.hint.as_str())
        },
        area,
        theme,
        false,
    );
}

fn draw_element_preview(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    images: &mut ImageRenderer,
) {
    use crate::core::PickerAction;
    let preview_icon = state
        .selected_element()
        .map(|(f, _)| f.icon())
        .unwrap_or("󰈈");
    // Preview inherits picker background (no separate bg).
    let block = Block::default()
        .borders(Borders::NONE)
        .title(Line::from(vec![Span::styled(
            format!(" {} Preview ", preview_icon),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )]))
        .border_style(Style::default().fg(theme.accent))
        .style(Style::default().bg(theme.picker_bg));
    frame.render_widget(block, area);
    let inner = Rect::new(
        area.x + 1,
        area.y + 1,
        area.width.saturating_sub(2),
        area.height.saturating_sub(1),
    );
    if inner.width < 6 || inner.height < 2 {
        return;
    }
    let Some((filter, entry)) = state.selected_element() else {
        return;
    };

    let scroll_line = match &entry.action {
        PickerAction::ScrollToLine(line) => Some(*line as usize),
        _ => None,
    };
    let doc = state.active_tab().and_then(|tab| tab.doc.as_ref());
    let placement_at = |kinds: &[MediaKind]| {
        scroll_line.and_then(|line| {
            doc.and_then(|doc| {
                doc.media
                    .iter()
                    .find(|p| p.line == line && kinds.contains(&p.kind))
                    .cloned()
            })
        })
    };
    let code_at = scroll_line.and_then(|line| {
        doc.and_then(|doc| doc.code.iter().find(|c| c.line as usize == line).cloned())
    });

    let mut y = inner.y;

    match filter {
        ElementFilter::RelatedLinks => {
            if let PickerAction::OpenLink(target) = &entry.action {
                if y < inner.bottom() {
                    frame.render_widget(
                        Paragraph::new(target.label.clone())
                            .wrap(Wrap { trim: true })
                            .style(
                                Style::default()
                                    .fg(theme.fg_bright)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        Rect::new(
                            inner.x,
                            y,
                            inner.width,
                            2.min(inner.bottom().saturating_sub(y)),
                        ),
                    );
                    y += 2;
                }
                if target.kind != LinkKind::Article {
                    if y < inner.bottom() {
                        frame.render_widget(
                            Paragraph::new(format!(
                                "{} · press enter to open",
                                link_kind_label(target.kind)
                            ))
                            .wrap(Wrap { trim: true })
                            .style(Style::default().fg(theme.fg_dim)),
                            Rect::new(inner.x, y, inner.width, inner.bottom().saturating_sub(y)),
                        );
                    }
                    return;
                }
                if state.picker_preview.loading && state.picker_preview.summary.is_none() {
                    frame.render_widget(
                        Paragraph::new(format!("{} fetching summary…", spinner(state)))
                            .alignment(Alignment::Center)
                            .style(Style::default().fg(theme.fg_dim)),
                        Rect::new(inner.x, y, inner.width, inner.bottom().saturating_sub(y)),
                    );
                    return;
                }
                if let Some(error) = &state.picker_preview.error {
                    frame.render_widget(
                        Paragraph::new(format!("⚠ {error}"))
                            .wrap(Wrap { trim: true })
                            .style(Style::default().fg(theme.warning)),
                        Rect::new(
                            inner.x,
                            y,
                            inner.width,
                            2.min(inner.bottom().saturating_sub(y)),
                        ),
                    );
                    y += 2;
                }
                // Summary image, if ready.
                if let Some(url) = &state.picker_preview.image {
                    let key = MediaSpec::new(url.clone(), MediaKind::Image).key();
                    let image_height = (inner.bottom().saturating_sub(y + 2)).min(6);
                    if image_height >= 2
                        && let Some(Loadable::Ready { value, .. }) = state.images.get(&key)
                    {
                        let frame_index = value.frame_at(Duration::from_millis(state.tick * 40)).0;
                        let area = Rect::new(inner.x, y, inner.width, image_height);
                        let (iw, ih) = value
                            .frames
                            .first()
                            .map(|f| (f.width(), f.height()))
                            .unwrap_or((100, 75));
                        let centered =
                            crate::render::images::ImageRenderer::fit_centered(area, iw, ih);
                        images.render_media(frame, &key, value, centered, frame_index);
                        y += image_height + 1;
                    }
                }
                if let Some(summary) = &state.picker_preview.summary {
                    if y < inner.bottom() {
                        frame.render_widget(
                            Paragraph::new(summary.clone())
                                .wrap(Wrap { trim: true })
                                .style(Style::default().fg(theme.fg_dim)),
                            Rect::new(inner.x, y, inner.width, inner.bottom().saturating_sub(y)),
                        );
                    }
                } else if y < inner.bottom() {
                    frame.render_widget(
                        Paragraph::new("no summary available")
                            .style(Style::default().fg(theme.muted_border)),
                        Rect::new(inner.x, y, inner.width, 1),
                    );
                }
            }
        }
        ElementFilter::Images => {
            let Some(placement) = placement_at(&[MediaKind::Image, MediaKind::Gif, MediaKind::Svg])
            else {
                frame.render_widget(
                    Paragraph::new("loading image…").style(Style::default().fg(theme.fg_dim)),
                    Rect::new(inner.x, y, inner.width, 1),
                );
                return;
            };
            if !placement.alt.is_empty() {
                frame.render_widget(
                    Paragraph::new(placement.alt.clone())
                        .wrap(Wrap { trim: true })
                        .style(Style::default().fg(theme.fg)),
                    Rect::new(
                        inner.x,
                        y,
                        inner.width,
                        2.min(inner.bottom().saturating_sub(y)),
                    ),
                );
                y += 2;
            }
            let key = placement.key.clone();
            let image_height = inner.bottom().saturating_sub(y);
            if image_height >= 2
                && let Some(Loadable::Ready { value, .. }) = state.images.get(&key)
            {
                let frame_index = value.frame_at(Duration::from_millis(state.tick * 40)).0;
                let area = Rect::new(inner.x, y, inner.width, image_height);
                let (iw, ih) = value
                    .frames
                    .first()
                    .map(|f| (f.width(), f.height()))
                    .unwrap_or((100, 75));
                let centered = crate::render::images::ImageRenderer::fit_centered(area, iw, ih);
                images.render_media(frame, &key, value, centered, frame_index);
            } else if image_height >= 1 {
                frame.render_widget(
                    Paragraph::new(format!("{} rendering image…", spinner(state)))
                        .style(Style::default().fg(theme.fg_dim)),
                    Rect::new(inner.x, y, inner.width, 1),
                );
            }
        }
        ElementFilter::Code => {
            let Some(code) = code_at else {
                frame.render_widget(
                    Paragraph::new("laying out code…").style(Style::default().fg(theme.fg_dim)),
                    Rect::new(inner.x, y, inner.width, 1),
                );
                return;
            };
            let language = code.language.as_deref().unwrap_or("code").to_string();
            frame.render_widget(
                Paragraph::new(format!("{} · {} lines", language, code.lines)).style(
                    Style::default()
                        .fg(theme.tertiary_accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Rect::new(inner.x, y, inner.width, 1),
            );
            y += 2;
            let lines = crate::render::syntax::highlight(
                &code.text,
                code.language.as_deref(),
                theme,
                state.config.render.syntax_highlight,
                inner.width.saturating_sub(2) as usize,
            );
            let visible = inner.bottom().saturating_sub(y) as usize;
            frame.render_widget(
                Paragraph::new(lines.into_iter().take(visible).collect::<Vec<_>>())
                    .style(Style::default().fg(theme.fg).bg(theme.picker_bg)),
                Rect::new(inner.x, y, inner.width, inner.bottom().saturating_sub(y)),
            );
        }
        ElementFilter::Audio => {
            let Some(placement) = placement_at(&[MediaKind::Audio, MediaKind::Video]) else {
                frame.render_widget(
                    Paragraph::new("loading audio…").style(Style::default().fg(theme.fg_dim)),
                    Rect::new(inner.x, y, inner.width, 1),
                );
                return;
            };
            let (_, url) = parse_media_key_ui(&placement.key);
            let key = placement.key.clone();
            let playing = state.audio.key.as_deref() == Some(key.as_str())
                && state.audio.status == crate::media::AudioStatus::Playing;
            let title = if placement.alt.is_empty() {
                url.clone()
            } else {
                placement.alt.clone()
            };
            frame.render_widget(
                Paragraph::new(format!("{} {}", if playing { "▶" } else { "♪" }, title))
                    .wrap(Wrap { trim: true })
                    .style(
                        Style::default()
                            .fg(theme.fg_bright)
                            .add_modifier(Modifier::BOLD),
                    ),
                Rect::new(
                    inner.x,
                    y,
                    inner.width,
                    2.min(inner.bottom().saturating_sub(y)),
                ),
            );
            y += 2;
            if y < inner.bottom() {
                let status_line = if playing {
                    format!(
                        "playing · {}/{} · p to pause",
                        position_label(state.audio.position),
                        position_label(state.audio.duration)
                    )
                } else if state.audio.key.as_deref() == Some(key.as_str())
                    && state.audio.data.is_some()
                {
                    "paused · p to play".to_string()
                } else if state.audio.data.is_none()
                    && state.audio.key.as_deref() == Some(key.as_str())
                {
                    format!("{} decoding…", spinner(state))
                } else {
                    "press p to play".to_string()
                };
                frame.render_widget(
                    Paragraph::new(status_line).style(Style::default().fg(theme.fg_dim)),
                    Rect::new(inner.x, y, inner.width, 1),
                );
                y += 1;
            }
            if y < inner.bottom() {
                frame.render_widget(
                    Paragraph::new("enter opens · p toggles playback")
                        .style(Style::default().fg(theme.muted_border)),
                    Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1),
                );
            }
        }
        ElementFilter::Headings => {
            let line = scroll_line.unwrap_or(0);
            frame.render_widget(
                Paragraph::new(format!("line {}", line + 1))
                    .style(Style::default().fg(theme.fg_dim)),
                Rect::new(inner.x, y, inner.width, 1),
            );
        }
    }
}

fn parse_media_key_ui(key: &str) -> (MediaKind, String) {
    for (prefix, kind) in [
        ("image:", MediaKind::Image),
        ("animation:", MediaKind::Gif),
        ("vector:", MediaKind::Svg),
        ("audio:", MediaKind::Audio),
        ("video:", MediaKind::Video),
        ("math:", MediaKind::Math),
        ("document:", MediaKind::Document),
    ] {
        if let Some(rest) = key.strip_prefix(prefix) {
            return (kind, rest.to_string());
        }
    }
    (MediaKind::Image, key.to_string())
}

fn position_label(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

fn draw_overlay(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    images: &mut ImageRenderer,
    regions: &mut Vec<HitRegion>,
) {
    use crate::core::Overlay;
    match state.overlay {
        Overlay::Help => {
            let popup = centered(
                area,
                area.width.saturating_sub(8).min(92),
                area.height.saturating_sub(4),
            );
            frame.render_widget(Clear, popup);
            frame.render_widget(
                Block::default()
                    .borders(Borders::NONE)
                    .border_style(Style::default().fg(theme.border_active))
                    .title(" Help · gtw ")
                    .style(Style::default().bg(theme.picker_bg).fg(theme.fg)),
                popup,
            );
            let inner = Rect::new(
                popup.x + 2,
                popup.y + 1,
                popup.width.saturating_sub(4),
                popup.height.saturating_sub(2),
            );
            let lines = help_lines(theme);
            let visible = inner.height as usize;
            let start = (state.help_scroll as usize).min(lines.len().saturating_sub(visible));
            let slice = lines
                .into_iter()
                .skip(start)
                .take(visible)
                .collect::<Vec<_>>();
            frame.render_widget(
                Paragraph::new(slice).style(Style::default().bg(theme.picker_bg)),
                inner,
            );
            hit(regions, popup, HitAction::HelpClose, 20);
        }
        Overlay::Activity => {
            let popup = centered(
                area,
                68.min(area.width.saturating_sub(4)),
                18.min(area.height.saturating_sub(4)),
            );
            frame.render_widget(Clear, popup);
            frame.render_widget(
                Block::default()
                    .borders(Borders::NONE)
                    .border_style(Style::default().fg(theme.border_active))
                    .title(" Activity ")
                    .style(Style::default().bg(theme.picker_bg).fg(theme.fg)),
                popup,
            );
            let inner = Rect::new(
                popup.x + 2,
                popup.y + 1,
                popup.width.saturating_sub(4),
                popup.height.saturating_sub(2),
            );
            if state.activity.is_empty() {
                frame.render_widget(
                    Paragraph::new("Idle. Network, decoding and cache work appears here.")
                        .wrap(Wrap { trim: true })
                        .style(Style::default().fg(theme.fg_dim)),
                    inner,
                );
            } else {
                let mut y = inner.y;
                for activity in &state.activity.activities {
                    if y >= inner.bottom() {
                        break;
                    }
                    frame.render_widget(
                        Paragraph::new(Line::from(vec![
                            Span::styled(
                                format!("{} ", spinner(state)),
                                Style::default().fg(theme.secondary_accent),
                            ),
                            Span::styled(
                                truncate(&activity.label, inner.width.saturating_sub(20) as usize),
                                Style::default().fg(theme.fg),
                            ),
                            Span::styled(
                                format!(
                                    "  {:?} · {}",
                                    activity.kind,
                                    activity.started_at.elapsed().as_secs_f64().round() as u64
                                ),
                                Style::default().fg(theme.fg_dim),
                            ),
                        ])),
                        Rect::new(inner.x, y, inner.width, 1),
                    );
                    y += 2;
                }
            }
            hit(regions, popup, HitAction::ActivityClose, 20);
        }
        Overlay::Toc => {
            let popup = centered(
                area,
                46.min(area.width.saturating_sub(4)),
                22.min(area.height.saturating_sub(4)),
            );
            frame.render_widget(Clear, popup);
            frame.render_widget(
                Block::default()
                    .borders(Borders::NONE)
                    .border_style(Style::default().fg(theme.border_active))
                    .title(" Contents ")
                    .title_bottom(" enter jump · esc close ")
                    .style(Style::default().bg(theme.picker_bg).fg(theme.fg)),
                popup,
            );
            let inner = Rect::new(
                popup.x + 2,
                popup.y + 1,
                popup.width.saturating_sub(4),
                popup.height.saturating_sub(3),
            );
            if let Some(doc) = state.active_tab().and_then(|tab| tab.doc.as_ref()) {
                let visible = inner.height as usize;
                let start = if state.toc_index >= visible {
                    state.toc_index + 1 - visible
                } else {
                    0
                };
                for (row, (index, entry)) in doc.toc.iter().enumerate().skip(start).enumerate() {
                    let y = inner.y.saturating_add(row as u16);
                    if y >= inner.bottom() {
                        break;
                    }
                    let selected = index == state.toc_index;
                    let indent = "  ".repeat(entry.level.saturating_sub(1) as usize);
                    frame.render_widget(
                        Paragraph::new(format!(
                            "{} {} {indent}{}",
                            if selected { "▸" } else { " " },
                            index + 1,
                            entry.title
                        ))
                        .style(
                            Style::default()
                                .fg(if selected {
                                    theme.selection_fg
                                } else {
                                    theme.fg
                                })
                                .bg(if selected {
                                    theme.selection_bg
                                } else {
                                    theme.picker_bg
                                }),
                        ),
                        Rect::new(inner.x, y, inner.width, 1),
                    );
                    hit(
                        regions,
                        Rect::new(inner.x, y, inner.width, 1),
                        HitAction::Toc(index),
                        21,
                    );
                }
            }
            hit(regions, popup, HitAction::CloseOverlay, 20);
        }
        Overlay::MediaViewer => draw_media_viewer(frame, state, area, theme, images, regions),
        Overlay::Peek => draw_peek(frame, state, area, theme, images, regions),
        Overlay::Calendar => draw_calendar(frame, state, area, theme, regions),
        Overlay::NewList => {
            let popup = centered(
                area,
                56.min(area.width.saturating_sub(4)),
                9.min(area.height.saturating_sub(4)),
            );
            frame.render_widget(Clear, popup);
            frame.render_widget(
                Block::default()
                    .borders(Borders::NONE)
                    .border_style(Style::default().fg(theme.border_active))
                    .title(" New reading list ")
                    .style(Style::default().bg(theme.picker_bg).fg(theme.fg)),
                popup,
            );
            let inner = Rect::new(popup.x + 2, popup.y + 2, popup.width.saturating_sub(4), 3);
            frame.render_widget(
                Paragraph::new("Name").style(Style::default().fg(theme.fg_dim)),
                Rect::new(inner.x, inner.y, inner.width, 1),
            );
            let value = state
                .new_list
                .as_ref()
                .map(|state| state.input.display_with_cursor())
                .unwrap_or_default();
            frame.render_widget(
                Paragraph::new(value)
                    .style(Style::default().fg(theme.fg_bright).bg(theme.elevated_bg)),
                Rect::new(inner.x, inner.y + 1, inner.width, 1),
            );
            let create = Rect::new(inner.x, inner.y + 3, 12, 1);
            frame.render_widget(
                Paragraph::new(" + create ").style(
                    Style::default()
                        .fg(theme.selection_fg)
                        .bg(theme.selection_bg),
                ),
                create,
            );
            hit(regions, create, HitAction::NewListSubmit, 22);
            let cancel = Rect::new(inner.x + 14, inner.y + 3, 10, 1);
            frame.render_widget(
                Paragraph::new(" cancel ")
                    .style(Style::default().fg(theme.fg_dim).bg(theme.elevated_bg)),
                cancel,
            );
            hit(regions, cancel, HitAction::CloseOverlay, 22);
        }
        Overlay::ConfirmDeleteList => {
            let popup = centered(
                area,
                58.min(area.width.saturating_sub(4)),
                9.min(area.height.saturating_sub(4)),
            );
            frame.render_widget(Clear, popup);
            frame.render_widget(
                Block::default()
                    .borders(Borders::NONE)
                    .border_style(Style::default().fg(theme.error))
                    .title(" Delete reading list? ")
                    .style(Style::default().bg(theme.picker_bg).fg(theme.fg)),
                popup,
            );
            let name = state.active_list_name();
            frame.render_widget(
                Paragraph::new(format!(
                    "Delete “{name}”? The articles stay cached and saved if bookmarked."
                ))
                .wrap(Wrap { trim: true })
                .style(Style::default().fg(theme.fg)),
                Rect::new(popup.x + 2, popup.y + 1, popup.width.saturating_sub(4), 3),
            );
            let yes = Rect::new(popup.x + 2, popup.bottom().saturating_sub(3), 10, 1);
            frame.render_widget(
                Paragraph::new(" yes (y) ")
                    .style(Style::default().fg(theme.selection_fg).bg(theme.error)),
                yes,
            );
            hit(regions, yes, HitAction::ConfirmDelete(true), 22);
            let no = Rect::new(popup.x + 14, popup.bottom().saturating_sub(3), 10, 1);
            frame.render_widget(
                Paragraph::new(" no (n) ")
                    .style(Style::default().fg(theme.fg).bg(theme.elevated_bg)),
                no,
            );
            hit(regions, no, HitAction::ConfirmDelete(false), 22);
        }
        Overlay::ConfirmSaveLinks => {
            let popup = centered(
                area,
                64.min(area.width.saturating_sub(4)),
                9.min(area.height.saturating_sub(4)),
            );
            frame.render_widget(Clear, popup);
            frame.render_widget(
                Block::default()
                    .borders(Borders::NONE)
                    .border_style(Style::default().fg(theme.accent))
                    .title(" Save linked articles for offline reading? ")
                    .style(Style::default().bg(theme.picker_bg).fg(theme.fg)),
                popup,
            );
            let count = state.confirm_save_links.as_ref().map(|v| v.len()).unwrap_or(0);
            frame.render_widget(
                Paragraph::new(format!(
                    "Found {count} Wikipedia links on this page. Download and cache them in the background?"
                ))
                .wrap(Wrap { trim: true })
                .style(Style::default().fg(theme.fg)),
                Rect::new(popup.x + 2, popup.y + 1, popup.width.saturating_sub(4), 3),
            );
            let yes = Rect::new(popup.x + 2, popup.bottom().saturating_sub(3), 12, 1);
            frame.render_widget(
                Paragraph::new(" save (y) ").style(
                    Style::default()
                        .fg(theme.selection_fg)
                        .bg(theme.selection_bg),
                ),
                yes,
            );
            hit(regions, yes, HitAction::ConfirmSaveLinks(true), 22);
            let no = Rect::new(popup.x + 16, popup.bottom().saturating_sub(3), 10, 1);
            frame.render_widget(
                Paragraph::new(" cancel ")
                    .style(Style::default().fg(theme.fg_dim).bg(theme.elevated_bg)),
                no,
            );
            hit(regions, no, HitAction::ConfirmSaveLinks(false), 22);
        }
        Overlay::About => draw_about_overlay(frame, state, area, theme, regions),
        Overlay::Welcome => draw_welcome_overlay(frame, state, area, theme, regions),
        Overlay::None => {}
    }
}

fn md_inline(text: &str, base: Style, theme: AppTheme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(start) = rest.find('`') {
            if start > 0 {
                spans.push(Span::styled(rest[..start].to_string(), base));
            }
            let after = &rest[start + 1..];
            if let Some(end) = after.find('`') {
                spans.push(Span::styled(
                    after[..end].to_string(),
                    Style::default()
                        .fg(theme.secondary_accent)
                        .add_modifier(Modifier::BOLD),
                ));
                rest = &after[end + 1..];
                continue;
            }
            spans.push(Span::styled(rest[start..start + 1].to_string(), base));
            rest = &rest[start + 1..];
        } else {
            spans.push(Span::styled(rest.to_string(), base));
            break;
        }
    }
    if spans.is_empty() {
        spans.push(Span::styled(String::new(), base));
    }
    spans
}

fn md_line(text: &str, theme: AppTheme) -> Line<'static> {
    let t = text.trim_end();
    if let Some(text) = t.strip_prefix("### ") {
        return Line::from(vec![
            Span::styled("### ", Style::default().fg(theme.fg_dim)),
            Span::styled(
                text.to_string(),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
        ]);
    }
    if let Some(text) = t.strip_prefix("## ") {
        return Line::from(vec![
            Span::styled("▌ ", Style::default().fg(theme.accent)),
            Span::styled(
                text.to_string(),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
        ]);
    }
    if let Some(text) = t.strip_prefix("# ") {
        return Line::from(vec![
            Span::styled("█ ", Style::default().fg(theme.accent)),
            Span::styled(
                text.to_string(),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            ),
        ]);
    }
    if let Some(rest) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
        let mut spans = vec![Span::styled(
            "  • ",
            Style::default().fg(theme.secondary_accent),
        )];
        spans.extend(md_inline(rest, Style::default().fg(theme.fg), theme));
        return Line::from(spans);
    }
    if t.trim().is_empty() {
        return Line::from("");
    }
    if t.chars().all(|c| c == '-' || c == '=' || c == ' ') && t.len() >= 3 {
        return Line::from(Span::styled(
            "─".repeat(24),
            Style::default().fg(theme.fg_dim),
        ));
    }
    Line::from(md_inline(t, Style::default().fg(theme.fg_dim), theme))
}

fn render_changelog_block(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    scroll: usize,
    title: &str,
    theme: AppTheme,
) {
    let block = Block::default()
        .borders(Borders::TOP)
        .title(Line::from(Span::styled(
            format!(" {title} (j/k to scroll) "),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )))
        .border_style(Style::default().fg(theme.fg_dim));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if state.welcome_changelog.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "No changelog available.",
                Style::default().fg(theme.fg_dim),
            ))),
            inner,
        );
        return;
    }
    let max = state.welcome_changelog.len().saturating_sub(1);
    let scroll = scroll.min(max);
    let lines: Vec<Line> = state
        .welcome_changelog
        .iter()
        .skip(scroll)
        .take(inner.height as usize)
        .map(|l| md_line(l, theme))
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_wordmark(frame: &mut Frame<'_>, area: Rect, theme: AppTheme) {
    let letters = ["g", "t", "w"];
    let letter_w = 8u16;
    let total_w = letter_w * letters.len() as u16;
    if area.width < total_w || area.height < 4 {
        let fallback = Paragraph::new(Line::from(Span::styled(
            "gtw",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )))
        .alignment(Alignment::Center);
        frame.render_widget(fallback, area);
        return;
    }
    let x0 = area.x + area.width.saturating_sub(total_w) / 2;
    for (i, ch) in letters.iter().enumerate() {
        let rect = Rect::new(x0 + i as u16 * letter_w, area.y, letter_w, area.height.min(8));
        let color = match i {
            0 => theme.accent,
            1 => theme.secondary_accent,
            _ => theme.tertiary_accent,
        };
        let big = BigText::builder()
            .pixel_size(PixelSize::Full)
            .style(Style::default().fg(color))
            .lines(vec![Line::from(*ch)])
            .build();
        frame.render_widget(big, rect);
    }
}

fn draw_about_overlay(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    regions: &mut Vec<HitRegion>,
) {
    let popup = centered(
        area,
        72.min(area.width.saturating_sub(4)),
        28.min(area.height.saturating_sub(4)),
    );
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Block::default()
            .borders(Borders::NONE)
            .border_style(Style::default().fg(theme.border_active))
            .title(" About ")
            .title_bottom(" esc close · j/k scroll changelog · s star ")
            .style(Style::default().bg(theme.picker_bg).fg(theme.fg)),
        popup,
    );
    let inner = Rect::new(
        popup.x + 2,
        popup.y + 1,
        popup.width.saturating_sub(4),
        popup.height.saturating_sub(2),
    );
    let mark_h = 8u16.min(inner.height.saturating_sub(10));
    let rows = Layout::vertical([
        Constraint::Length(mark_h),
        Constraint::Length(1),
        Constraint::Length(7),
        Constraint::Min(0),
    ])
    .split(inner);
    draw_wordmark(frame, rows[0], theme);
    let version = option_env!("CARGO_PKG_VERSION").unwrap_or("0.2.3");
    let dim = Style::default().fg(theme.fg_dim);
    let accent = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let lines = vec![
        Line::from(Span::styled("Press s to star", accent)),
        Line::from(Span::styled("github.com/craftty-org/gtw", dim)),
        Line::from(""),
        Line::from(Span::styled(format!("v{version}"), accent)),
        Line::from(""),
        Line::from(Span::styled("Copyright (C) 2026, prjctimg", dim)),
        Line::from(Span::styled("License GPL-3.0", dim)),
    ];
    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), rows[2]);
    if rows[3].height > 2 {
        render_changelog_block(frame, rows[3], state, state.about_scroll, "Changelog", theme);
    }
    hit(regions, popup, HitAction::CloseOverlay, 20);
}

fn draw_welcome_overlay(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    regions: &mut Vec<HitRegion>,
) {
    let popup = centered(
        area,
        76.min(area.width.saturating_sub(4)),
        30.min(area.height.saturating_sub(4)),
    );
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Block::default()
            .borders(Borders::NONE)
            .border_style(Style::default().fg(theme.border_active))
            .title(" Welcome ")
            .title_bottom(" esc close · j/k scroll changelog · s star ")
            .style(Style::default().bg(theme.picker_bg).fg(theme.fg)),
        popup,
    );
    let inner = Rect::new(
        popup.x + 2,
        popup.y + 1,
        popup.width.saturating_sub(4),
        popup.height.saturating_sub(2),
    );
    let mark_h = 8u16.min(inner.height.saturating_sub(12));
    let rows = Layout::vertical([
        Constraint::Length(mark_h),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Min(0),
    ])
    .split(inner);
    draw_wordmark(frame, rows[0], theme);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "Wikipedia in your terminal.",
            Style::default().fg(theme.fg),
        )))
        .alignment(Alignment::Center),
        rows[2],
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "github.com/craftty-org/gtw",
            Style::default().fg(theme.accent),
        )))
        .alignment(Alignment::Center),
        rows[3],
    );
    let hint = Line::from(vec![
        Span::styled(
            "Press s to star",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("   "),
        Span::styled("esc: close", Style::default().fg(theme.fg_dim)),
    ]);
    frame.render_widget(Paragraph::new(hint).alignment(Alignment::Center), rows[4]);
    if rows[5].height > 2 {
        render_changelog_block(frame, rows[5], state, state.welcome_scroll, "Changelog", theme);
    }
    hit(regions, popup, HitAction::CloseOverlay, 20);
}

fn draw_calendar(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    regions: &mut Vec<HitRegion>,
) {
    use chrono::Datelike;
    let cursor = state.calendar.cursor;
    let today = state.calendar.today;

    let popup = centered(
        area,
        30.min(area.width.saturating_sub(4)),
        12.min(area.height.saturating_sub(4)),
    );
    frame.render_widget(Clear, popup);
    let title = format!(" {} ", cursor.format("%B %Y"));
    frame.render_widget(
        Block::default()
            .borders(Borders::NONE)
            .border_style(Style::default().fg(theme.border_active))
            .title(Span::styled(
                title,
                Style::default()
                    .fg(theme.fg_bright)
                    .add_modifier(Modifier::BOLD),
            ))
            .title_bottom(Span::styled(
                " ↔ day · ↕ week · PgUp/PgDn month · enter go · t today ",
                Style::default().fg(theme.fg_dim),
            ))
            .style(Style::default().bg(theme.picker_bg).fg(theme.fg)),
        popup,
    );

    let inner = Rect::new(
        popup.x + 2,
        popup.y + 1,
        popup.width.saturating_sub(4),
        popup.height.saturating_sub(2),
    );

    // Header row: month nav arrows on the ends, weekday names in the middle.
    let weekdays = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];
    let mut header = vec![Span::styled(
        " ‹ ",
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )];
    for day in weekdays {
        header.push(Span::styled(
            format!("{day} "),
            Style::default().fg(theme.secondary_accent),
        ));
    }
    header.push(Span::styled(
        " › ",
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ));
    frame.render_widget(
        Paragraph::new(Line::from(header)).style(Style::default().bg(theme.picker_bg)),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    hit(
        regions,
        Rect::new(inner.x, inner.y, 3, 1),
        HitAction::CalendarMonth(-1),
        21,
    );
    hit(
        regions,
        Rect::new(inner.right().saturating_sub(3), inner.y, 3, 1),
        HitAction::CalendarMonth(1),
        21,
    );

    // Grid: weeks starting Sunday, 7 columns x 6 rows of day cells.
    let first = cursor.with_day(1).unwrap_or(cursor);
    let leading = first.weekday().num_days_from_sunday() as usize;
    let days = days_in_month(cursor.year(), cursor.month());
    let cell_width = 3u16;
    let grid_y = inner.y + 1;
    for row in 0..6u16 {
        if grid_y + row >= inner.bottom() {
            break;
        }
        for col in 0..7u16 {
            let index = row as i32 * 7 + col as i32 - leading as i32;
            let day_x = inner.x + col * cell_width;
            if index < 0 || index as u32 >= days {
                continue;
            }
            let day = index as u32 + 1;
            let Some(date) = cursor.with_day(day) else {
                continue;
            };
            let selected = date == cursor;
            let is_today = date == today;
            let future = date > today;
            let style = if selected {
                Style::default()
                    .fg(theme.selection_fg)
                    .bg(theme.selection_bg)
                    .add_modifier(Modifier::BOLD)
            } else if future {
                Style::default().fg(theme.muted_border)
            } else if is_today {
                // Theme-aware pill: accent background with the theme's
                // background as the contrasting foreground.
                Style::default()
                    .fg(theme.bg)
                    .bg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.fg)
            };
            let cell_bg = if is_today && !selected && !future {
                theme.accent
            } else {
                theme.picker_bg
            };
            frame.render_widget(
                Paragraph::new(format!("{day:>2} ")).style(style.bg(cell_bg)),
                Rect::new(day_x, grid_y + row, cell_width, 1),
            );
            hit(
                regions,
                Rect::new(day_x, grid_y + row, cell_width, 1),
                HitAction::CalendarDay(date),
                22,
            );
        }
    }
}

fn draw_peek(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    images: &mut ImageRenderer,
    regions: &mut Vec<HitRegion>,
) {
    let peek = &state.peek;
    let width = (area.width.saturating_mul(2) / 3)
        .clamp(44, 72)
        .min(area.width.saturating_sub(4));
    let height = (area.height.saturating_mul(2) / 3)
        .clamp(12, 22)
        .min(area.height.saturating_sub(4));
    let popup = centered(area, width, height);
    frame.render_widget(Clear, popup);
    let title = format!(
        "  👀  peek · {} ",
        truncate(&peek.title, popup.width.saturating_sub(18) as usize)
    );
    frame.render_widget(
        Block::default()
            .borders(Borders::NONE)
            .border_style(Style::default().fg(theme.border_active))
            .title(Span::styled(
                title,
                Style::default()
                    .fg(theme.fg_bright)
                    .add_modifier(Modifier::BOLD),
            ))
            .title_bottom(Span::styled(
                if peek
                    .target
                    .as_ref()
                    .is_some_and(|t| t.kind == LinkKind::Article)
                {
                    " ctrl+j/k scroll · enter open · esc close "
                } else {
                    " ctrl+j/k scroll · esc close "
                },
                Style::default().fg(theme.fg_dim),
            ))
            .style(Style::default().bg(theme.picker_bg).fg(theme.fg)),
        popup,
    );
    let close = Rect::new(popup.right().saturating_sub(5), popup.y, 3, 1);
    frame.render_widget(
        Paragraph::new(" × ").style(Style::default().fg(theme.error).bg(theme.picker_bg)),
        close,
    );
    hit(regions, close, HitAction::PeekClose, 23);

    let inner = Rect::new(
        popup.x + 2,
        popup.y + 1,
        popup.width.saturating_sub(4),
        popup.height.saturating_sub(2),
    );
    if peek.loading && peek.summary.is_none() {
        frame.render_widget(
            Paragraph::new(format!("{} fetching summary…", spinner(state)))
                .alignment(Alignment::Center)
                .style(Style::default().fg(theme.fg_dim).bg(theme.picker_bg)),
            inner,
        );
        return;
    }
    let mut y = inner.y;
    // Preview image first when available and there is room.
    if let Some(url) = &peek.image {
        let key = MediaSpec::new(url.clone(), MediaKind::Image).key();
        let image_height = (inner.height.saturating_sub(4)).min(10);
        if image_height >= 3
            && let Some(Loadable::Ready { value, .. }) = state.images.get(&key)
        {
            let frame_index = value.frame_at(Duration::from_millis(state.tick * 40)).0;
            let area = Rect::new(inner.x, y, inner.width, image_height);
            let (iw, ih) = value
                .frames
                .first()
                .map(|f| (f.width(), f.height()))
                .unwrap_or((100, 75));
            let centered = crate::render::images::ImageRenderer::fit_centered(area, iw, ih);
            images.render_media(frame, &key, value, centered, frame_index);
            y += image_height + 1;
        }
    }
    if let Some(error) = &peek.error {
        frame.render_widget(
            Paragraph::new(format!("⚠ {}", truncate(error, inner.width as usize)))
                .style(Style::default().fg(theme.warning).bg(theme.picker_bg)),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 2;
    }
    if y < inner.bottom() {
        let summary = peek.summary.clone().unwrap_or_default();
        let target = peek
            .target
            .as_ref()
            .map(|t| t.target.clone())
            .unwrap_or_default();
        frame.render_widget(
            Paragraph::new(summary)
                .wrap(Wrap { trim: true })
                .scroll((state.peek.scroll, 0))
                .style(Style::default().fg(theme.fg).bg(theme.picker_bg)),
            Rect::new(
                inner.x,
                y,
                inner.width,
                inner.bottom().saturating_sub(y).saturating_sub(2),
            ),
        );
        if !target.is_empty() && inner.height > 4 {
            frame.render_widget(
                Paragraph::new(format!(
                    "↗ {}",
                    truncate(&target, inner.width.saturating_sub(3) as usize)
                ))
                .style(
                    Style::default()
                        .fg(theme.secondary_accent)
                        .bg(theme.picker_bg),
                ),
                Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1),
            );
        }
    }
}

fn draw_media_viewer(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    theme: AppTheme,
    images: &mut ImageRenderer,
    regions: &mut Vec<HitRegion>,
) {
    let Some(spec) = state.media_viewer.as_ref() else {
        return;
    };
    let popup = centered(
        area,
        area.width.saturating_sub(6),
        area.height.saturating_sub(3),
    );
    frame.render_widget(Clear, popup);
    let title = if spec.title.is_empty() {
        " Media viewer ".to_string()
    } else {
        format!(
            " {} ",
            truncate(&spec.title, popup.width.saturating_sub(6) as usize)
        )
    };
    frame.render_widget(
        Block::default()
            .borders(Borders::NONE)
            .border_style(Style::default().fg(theme.border_active))
            .title(title)
            .title_bottom(" space play/pause · esc close ")
            .style(Style::default().bg(theme.picker_bg).fg(theme.fg)),
        popup,
    );
    let close = Rect::new(popup.right().saturating_sub(5), popup.y, 3, 1);
    frame.render_widget(
        Paragraph::new(" × ").style(Style::default().fg(theme.error).bg(theme.picker_bg)),
        close,
    );
    hit(regions, close, HitAction::CloseOverlay, 23);
    let inner = Rect::new(
        popup.x + 2,
        popup.y + 1,
        popup.width.saturating_sub(4),
        popup.height.saturating_sub(3),
    );
    let key = if spec.kind == MediaKind::Math {
        format!("math:{}", spec.url)
    } else {
        spec.key()
    };
    match spec.kind {
        MediaKind::Video => {
            if state.video.key.as_deref() == Some(key.as_str()) {
                let media_area = Rect::new(
                    inner.x,
                    inner.y,
                    inner.width,
                    inner.height.saturating_sub(2),
                );
                draw_video(frame, state, images, media_area, theme);
                draw_player_bar(frame, state, theme, regions, media_area);
            } else {
                draw_media_viewer_status(frame, inner, theme, "Decoding video frames…", state);
            }
        }
        MediaKind::Audio => {
            if state.audio.data.is_some() {
                let media_area = Rect::new(
                    inner.x,
                    inner.y,
                    inner.width,
                    inner.height.saturating_sub(2),
                );
                draw_audio(frame, state, media_area, theme);
                draw_player_bar(frame, state, theme, regions, media_area);
            } else {
                draw_media_viewer_status(frame, inner, theme, "Loading audio…", state);
            }
        }
        MediaKind::Math => {
            draw_loaded_media(frame, state, images, inner, theme, &key, true);
        }
        _ => {
            draw_loaded_media(frame, state, images, inner, theme, &key, false);
        }
    }
}

fn draw_player_bar(
    frame: &mut Frame<'_>,
    state: &AppState,
    theme: AppTheme,
    regions: &mut Vec<HitRegion>,
    area: Rect,
) {
    let playing = match state.media_viewer.as_ref().map(|spec| spec.kind) {
        Some(MediaKind::Audio) => state.audio.status == crate::media::AudioStatus::Playing,
        _ => state.video.playing,
    };
    let (position, duration) = match state.media_viewer.as_ref().map(|spec| spec.kind) {
        Some(MediaKind::Audio) => (state.audio.position, state.audio.duration),
        _ => (state.video.position, state.video.duration),
    };
    let progress = if duration > 0.0 {
        (position / duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let bar = Rect::new(
        area.x,
        area.bottom().saturating_sub(2),
        area.width.saturating_sub(10),
        1,
    );
    let filled = (bar.width as f64 * progress).round() as u16;
    for x in 0..bar.width {
        let ch = if x < filled { "━" } else { "─" };
        frame.render_widget(
            Paragraph::new(ch).style(
                Style::default()
                    .fg(if x < filled {
                        theme.accent
                    } else {
                        theme.muted_border
                    })
                    .bg(theme.picker_bg),
            ),
            Rect::new(bar.x + x, bar.y, 1, 1),
        );
    }
    for segment in 0..20u16 {
        let x = bar.x + (bar.width * segment / 20);
        let width = (bar.width / 20).max(1);
        hit(
            regions,
            Rect::new(x, bar.y, width, 1),
            HitAction::MediaSeek((segment as f64 + 0.5) / 20.0),
            24,
        );
    }
    let play = Rect::new(bar.right().saturating_add(1), bar.y, 5, 1);
    frame.render_widget(
        Paragraph::new(if playing { " ❚❚ " } else { " ▶ " }).style(
            Style::default()
                .fg(theme.selection_fg)
                .bg(theme.selection_bg),
        ),
        play,
    );
    hit(regions, play, HitAction::MediaPlayPause, 24);
}

fn draw_media_viewer_status(
    frame: &mut Frame<'_>,
    area: Rect,
    theme: AppTheme,
    label: &str,
    state: &AppState,
) {
    frame.render_widget(
        Paragraph::new(format!("{} {label}", spinner(state)))
            .alignment(Alignment::Center)
            .style(Style::default().fg(theme.fg_dim).bg(theme.picker_bg)),
        area,
    );
}

fn draw_toast(frame: &mut Frame<'_>, state: &AppState, area: Rect, theme: AppTheme) {
    let Some(toast) = &state.toast else {
        return;
    };
    if toast.expired() {
        return;
    }
    let width = (toast.text.width() as u16 + 6)
        .clamp(20, 54)
        .min(area.width.saturating_sub(2));
    let popup = Rect::new(
        area.right().saturating_sub(width + 1),
        area.bottom().saturating_sub(4),
        width,
        3,
    );
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Block::default()
            .borders(Borders::NONE)
            .border_style(Style::default().fg(if toast.error {
                theme.error
            } else {
                theme.notification_border
            }))
            .style(Style::default().bg(theme.elevated_bg).fg(theme.fg)),
        popup,
    );
    frame.render_widget(
        Paragraph::new(truncate(&toast.text, width.saturating_sub(4) as usize)).style(
            Style::default()
                .fg(if toast.error { theme.error } else { theme.fg })
                .bg(theme.elevated_bg),
        ),
        Rect::new(popup.x + 2, popup.y + 1, width.saturating_sub(4), 1),
    );
}

fn draw_load_state<T>(
    frame: &mut Frame<'_>,
    state: &AppState,
    area: Rect,
    loadable: &Loadable<T>,
    label: &str,
) -> bool {
    if loadable.value().is_some() {
        if loadable.is_loading() || loadable.error().is_some() {
            let banner = if let Some(error) = loadable.error() {
                format!(" ! {} ", error.message)
            } else {
                format!(
                    " {} refreshing {} ",
                    spinner(state),
                    loadable.stage().map(LoadStage::label).unwrap_or("")
                )
            };
            frame.render_widget(
                Paragraph::new(banner).style(
                    Style::default()
                        .fg(if loadable.error().is_some() {
                            theme_color(state).error
                        } else {
                            theme_color(state).secondary_accent
                        })
                        .bg(theme_color(state).elevated_bg),
                ),
                Rect::new(area.x, area.y, area.width, 1),
            );
        }
        return false;
    }
    match loadable {
        Loadable::Failed { error, .. } => draw_error(frame, state, area, error, label),
        Loadable::Unsupported { reason, .. } => {
            empty_state(frame, area, theme_color(state), "Unsupported", reason);
        }
        Loadable::Idle
        | Loadable::Queued { .. }
        | Loadable::Loading { .. }
        | Loadable::Refreshing { .. } => {
            draw_skeleton(frame, state, area, label);
        }
        Loadable::Ready { .. } => {}
    }
    true
}

fn draw_skeleton(frame: &mut Frame<'_>, state: &AppState, area: Rect, label: &str) {
    let theme = theme_color(state);
    let elapsed = state
        .home
        .started_at()
        .map(|started| started.elapsed())
        .unwrap_or_default();
    let timed_out = elapsed >= std::time::Duration::from_secs(45);
    let title = if timed_out {
        format!(
            " {label} · timed out after {}s — press r to retry ",
            elapsed.as_secs()
        )
    } else {
        format!(" {} · {} {}s ", label, spinner(state), elapsed.as_secs())
    };
    frame.render_widget(
        Block::default()
            .borders(Borders::NONE)
            .border_style(Style::default().fg(if timed_out {
                theme.warning
            } else {
                theme.muted_border
            }))
            .title(Span::styled(
                title,
                Style::default().fg(if timed_out {
                    theme.warning
                } else {
                    theme.secondary_accent
                }),
            ))
            .style(Style::default().bg(theme.bg)),
        area,
    );
    let inner = Rect::new(
        area.x + 2,
        area.y + 2,
        area.width.saturating_sub(4),
        area.height.saturating_sub(3),
    );
    let mut lines = Vec::new();
    let widths = [78u16, 54, 91, 67, 42, 83, 58];
    for (index, width) in widths.iter().enumerate() {
        if index as u16 >= inner.height {
            break;
        }
        let w = (*width as u32 * inner.width as u32 / 100).max(4) as usize;
        lines.push(Line::from(Span::styled(
            "░".repeat(w),
            Style::default().fg(theme.elevated_bg),
        )));
        lines.push(Line::from(""));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_error(frame: &mut Frame<'_>, state: &AppState, area: Rect, error: &LoadError, label: &str) {
    let theme = theme_color(state);
    frame.render_widget(
        Block::default()
            .borders(Borders::NONE)
            .border_style(Style::default().fg(theme.error))
            .title(format!(" {label} "))
            .style(Style::default().bg(theme.bg)),
        area,
    );
    let inner = Rect::new(
        area.x + 3,
        area.y + 2,
        area.width.saturating_sub(6),
        area.height.saturating_sub(4),
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                "⚠ ",
                Style::default()
                    .fg(theme.error)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                error.message.clone(),
                Style::default()
                    .fg(theme.fg_bright)
                    .add_modifier(Modifier::BOLD),
            ),
        ]))
        .wrap(Wrap { trim: true }),
        Rect::new(inner.x, inner.y, inner.width, 4),
    );
    if inner.height > 6 {
        frame.render_widget(
            Paragraph::new(format!(
                "{}\n\nPress r or click here to retry.\nCtrl+C quits safely; cached reading still works offline.",
                error.hint().unwrap_or("")
            ))
            .wrap(Wrap { trim: true })
            .style(Style::default().fg(theme.fg_dim)),
            Rect::new(inner.x, inner.y + 5, inner.width, inner.height.saturating_sub(5)),
        );
    }
}

fn empty_state(frame: &mut Frame<'_>, area: Rect, theme: AppTheme, title: &str, body: &str) {
    let copy = vec![
        Line::from(Span::styled(
            title.to_string(),
            Style::default()
                .fg(theme.fg_bright)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            body.to_string(),
            Style::default().fg(theme.fg_dim),
        )),
    ];
    frame.render_widget(
        Paragraph::new(copy)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true })
            .style(Style::default().bg(theme.bg).fg(theme.fg)),
        area,
    );
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    )
}

fn relative_time(ts: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let delta = (now - ts).max(0);
    if delta < 60 {
        "just now".into()
    } else if delta < 3600 {
        format!("{}m ago", delta / 60)
    } else if delta < 86_400 {
        format!("{}h ago", delta / 3600)
    } else {
        format!("{}d ago", delta / 86_400)
    }
}

fn link_kind_label(kind: LinkKind) -> &'static str {
    match kind {
        LinkKind::Article => "article",
        LinkKind::External => "web",
        LinkKind::Media => "media",
        LinkKind::Citation => "citation",
    }
}

fn theme_color(state: &AppState) -> AppTheme {
    state.theme()
}

fn help_lines(theme: AppTheme) -> Vec<Line<'static>> {
    let key = Style::default()
        .fg(theme.secondary_accent)
        .add_modifier(Modifier::BOLD);
    let dim = Style::default().fg(theme.fg_dim);
    let mut lines = vec![
        Line::from(Span::styled(
            "gtw — Wikipedia in your terminal",
            Style::default()
                .fg(theme.fg_bright)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "Mouse-first: click navigation, feed stories, links, images, and controls. Scroll the wheel to move.",
            dim,
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("  /  ", key),
            Span::styled("Search Wikipedia and your offline cache", dim),
        ]),
        Line::from(vec![
            Span::styled("  o  ", key),
            Span::styled(
                "Open the offline library picker (ctrl+o from an article)",
                dim,
            ),
        ]),
        Line::from(vec![
            Span::styled("  l  ", key),
            Span::styled("Browse reading lists (ctrl+l from anywhere)", dim),
        ]),
        Line::from(vec![
            Span::styled("  n  ", key),
            Span::styled("Create a new reading list", dim),
        ]),
        Line::from(vec![
            Span::styled("  b y ", key),
            Span::styled("Saved (bookmarks) and history shortcuts", dim),
        ]),
        Line::from(vec![
            Span::styled("  a / alt+a ", key),
            Span::styled(
                "Add current article (a) or highlighted link article (alt+a) to a reading list",
                dim,
            ),
        ]),
        Line::from(vec![
            Span::styled("  alt+space ", key),
            Span::styled("Open the navigation picker (Home, saved, lists…)", dim),
        ]),
        Line::from(vec![
            Span::styled("  alt+e / alt+c ", key),
            Span::styled(
                "Article outline picker (alt+e, [ ] filters) and table of contents overlay (alt+c)",
                dim,
            ),
        ]),
        Line::from(vec![
            Span::styled("  alt+` ", key),
            Span::styled("Open tabs picker (x closes a tab)", dim),
        ]),
        Line::from(vec![
            Span::styled("  alt+d ", key),
            Span::styled("Jump-to-date calendar for the daily feed", dim),
        ]),
        Line::from(vec![
            Span::styled("  alt+h alt+o alt+l alt+t ", key),
            Span::styled(
                "History, saved+offline, reading lists, and themes pickers",
                dim,
            ),
        ]),
        Line::from(vec![
            Span::styled("  ctrl+f / / ", key),
            Span::styled(
                "Find in article (matches highlighted) and search picker",
                dim,
            ),
        ]),
        Line::from(vec![
            Span::styled("  : or ; ", key),
            Span::styled("Command palette picker", dim),
        ]),
        Line::from(vec![
            Span::styled("  ctrl+k ", key),
            Span::styled(
                "Peek link/article preview (enter opens article; hover auto-peek configurable)",
                dim,
            ),
        ]),
        Line::from(vec![
            Span::styled("  alt+j / alt+k ", key),
            Span::styled(
                "Article: jump next/previous link (vim-style, configurable peek)",
                dim,
            ),
        ]),
        Line::from(vec![
            Span::styled("  alt+c ", key),
            Span::styled("Table of contents overlay", dim),
        ]),
        Line::from(vec![
            Span::styled("  ctrl+f ", key),
            Span::styled("Find within the article (Enter/Up/Down jump matches)", dim),
        ]),
        Line::from(vec![
            Span::styled("  : / ; ", key),
            Span::styled("Command palette: navigation and runnable commands", dim),
        ]),
        Line::from(vec![
            Span::styled("  j/k ↑/↓ ", key),
            Span::styled("Move or scroll freely; wheel and PgUp/PgDn too", dim),
        ]),
        Line::from(vec![
            Span::styled("  ctrl+k ", key),
            Span::styled(
                "Peek the hovered link (or first visible link): summary + image",
                dim,
            ),
        ]),
        Line::from(vec![
            Span::styled("  enter ", key),
            Span::styled("Open selection; click a link to follow it", dim),
        ]),
        Line::from(vec![
            Span::styled("  B  ", key),
            Span::styled("Bookmark the current article (pinned, never expires)", dim),
        ]),
        Line::from(vec![
            Span::styled("  a  ", key),
            Span::styled("Add the current article to a reading list", dim),
        ]),
        Line::from(vec![
            Span::styled("  r  ", key),
            Span::styled("Refresh the current feed or article", dim),
        ]),
        Line::from(vec![
            Span::styled("  ctrl+o ", key),
            Span::styled("While reading: open the article in your browser", dim),
        ]),
        Line::from(vec![
            Span::styled("  space ", key),
            Span::styled("Play/pause audio or video", dim),
        ]),
        Line::from(vec![
            Span::styled("  ctrl+b ", key),
            Span::styled("Toggle the left navigation sidebar", dim),
        ]),
        Line::from(vec![
            Span::styled("  alt+z ", key),
            Span::styled("Toggle zen reading mode (article)", dim),
        ]),
        Line::from(vec![
            Span::styled("  alt+= / alt+- ", key),
            Span::styled("Adjust zen dimming strength", dim),
        ]),
        Line::from(vec![
            Span::styled("  :about / :welcome ", key),
            Span::styled("Open About or Welcome via command palette", dim),
        ]),
        Line::from(vec![
            Span::styled("  ?  ", key),
            Span::styled("This help overlay", dim),
        ]),
        Line::from(vec![
            Span::styled("  alt+h alt+o alt+l alt+t ", key),
            Span::styled(
                "History, saved+offline ([ ] categories), lists, themes",
                dim,
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Offline: articles are HTML-parsed, zstd-compressed at rest, and refreshed on every open. The 3-day timer slides on each read; bookmarks and reading-list entries are exempt.",
            dim,
        )),
        Line::from(Span::styled(
            "Media: images/GIF/SVG via ratatui-image, math via RaTeX + resvg, audio via Symphonia + rodio, video via pure-Rust zvidlib (VP8/VP9 WebM previews).",
            dim,
        )),
        Line::from(Span::styled(
            "Data: Wikipedia action API, Wikimedia featured feed, and Wikimedia Commons. gtw is not affiliated with the Wikimedia Foundation.",
            dim,
        )),
        Line::from(Span::styled(
            "Inspired by nullspace's terminal math rendering. Licensed GPL-3.0.",
            dim,
        )),
        Line::from(""),
        Line::from(Span::styled("q or ctrl+c quits. esc closes overlays.", key)),
    ];
    lines.truncate(140);
    lines
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use crate::core::{LoadStage, Overlay};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const WIDTH: u16 = 100;
    const HEIGHT: u16 = 30;

    fn loading<T>() -> Loadable<T> {
        Loadable::Loading {
            stage: LoadStage::Downloading,
            progress: None,
            started_at: std::time::Instant::now(),
            previous: None,
            cancel: tokio_util::sync::CancellationToken::new(),
        }
    }

    fn state() -> AppState {
        use chrono::NaiveDate;
        let mut s = AppState::new(crate::core::Config::default(), false);
        let fixed = NaiveDate::from_ymd_opt(2026, 11, 5).unwrap();
        s.feed_date = fixed;
        s.calendar.cursor = fixed;
        s.calendar.today = fixed;
        s
    }

    fn render(name: &str, state: &mut AppState) {
        let backend = TestBackend::new(WIDTH, HEIGHT);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let mut images = ImageRenderer::headless();
        terminal
            .draw(|frame| draw(frame, state, &mut images))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let mut rendered = String::new();
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                rendered.push_str(buffer[(x, y)].symbol());
            }
            rendered.push('\n');
            while rendered.ends_with(" \n") {
                rendered.pop();
                rendered.pop();
                rendered.push('\n');
            }
        }
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/snapshots")
            .join(format!("{name}.txt"));
        if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
            std::fs::create_dir_all(path.parent().expect("snapshot dir")).expect("mkdir");
            std::fs::write(&path, &rendered).expect("write snapshot");
            return;
        }
        let expected = std::fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!(
                "missing snapshot {} ({error}); run UPDATE_SNAPSHOTS=1 cargo test",
                path.display()
            )
        });
        assert_eq!(rendered, expected, "snapshot changed: {}", path.display());
    }

    #[test]
    fn loading_states_match_snapshots() {
        use chrono::NaiveDate;
        let fixed = NaiveDate::from_ymd_opt(2026, 11, 5).unwrap();
        let mut home = state();
        home.screen = Screen::Home;
        home.home = loading();
        home.feed_date = fixed;
        home.calendar.cursor = fixed;
        home.calendar.today = fixed;
        render("loading_home", &mut home);

        let mut article = state();
        article.open_article("Terminal emulator", true);
        render("loading_article", &mut article);

        let mut bookmarks = state();
        bookmarks.screen = Screen::Bookmarks;
        bookmarks.bookmarks = loading();
        render("loading_bookmarks", &mut bookmarks);

        let mut history = state();
        history.screen = Screen::History;
        history.history = loading();
        render("loading_history", &mut history);

        let mut lists = state();
        lists.screen = Screen::Lists;
        lists.lists = loading();
        render("loading_lists", &mut lists);

        let mut detail = state();
        detail.screen = Screen::ListDetail;
        detail.active_list = Some(1);
        detail.list_items = loading();
        render("loading_list_detail", &mut detail);

        let mut themes = state();
        themes.screen = Screen::Home;
        themes.open_theme_picker();
        render("theme_picker", &mut themes);

        let mut help = state();
        help.screen = Screen::Home;
        help.overlay = Overlay::Help;
        render("overlay_help", &mut help);
    }

    #[test]
    fn feed_tasks_match_snapshots() {
        use crate::core::{FeedItem, FeedKind, FeedSection};
        use chrono::NaiveDate;

        // Navigating to a previous date: the new date's spinner replaces the
        // previous date's feed while loading.
        let mut stale = state();
        stale.screen = Screen::Home;
        let previous = Feed {
            date: NaiveDate::from_ymd_opt(2026, 11, 4).unwrap(),
            sections: Vec::new(),
            fetched_at: 0,
            source: Source::Cache,
        };
        stale.home = Loadable::Refreshing {
            stage: LoadStage::Connecting,
            progress: None,
            previous: std::sync::Arc::new(previous),
            started_at: std::time::Instant::now(),
            cancel: tokio_util::sync::CancellationToken::new(),
        };
        stale.feed_date = NaiveDate::from_ymd_opt(2026, 11, 5).unwrap();
        render("loading_home_stale", &mut stale);

        // Feed headings get whitespace around them; trending entries carry
        // bracketed numbers and wrap long sentences across rows.
        let item = |title: &str| FeedItem {
            title: title.to_string(),
            subtitle: String::new(),
            extract: String::new(),
            thumbnail: None,
            url: None,
            meta: None,
        };
        let mut feed = state();
        feed.screen = Screen::Home;
        feed.home = Loadable::ready(
            Feed {
                date: NaiveDate::from_ymd_opt(2026, 11, 5).unwrap(),
                sections: vec![
                    FeedSection {
                        kind: FeedKind::FeaturedArticle,
                        items: vec![item("Lead story that leads the feed")],
                    },
                    FeedSection {
                        kind: FeedKind::MostRead,
                        items: vec![
                            item("A very long most-read headline that wraps across rows"),
                            item("Second most-read story"),
                        ],
                    },
                ],
                fetched_at: 0,
                source: Source::Cache,
            },
            Source::Cache,
        );
        feed.trending_pool = vec![
            "A very long trending headline that should wrap onto a second row".to_string(),
            "Second trending entry".to_string(),
        ];
        render("feed_headings_and_trending", &mut feed);

        // Picture of the day gets a hero card; other image items get compact cards.
        let potd = FeedItem {
            title: "A calm lake at sunrise".to_string(),
            subtitle: "Photo credit: Example".to_string(),
            extract: "Morning light reflects over still water.".to_string(),
            thumbnail: Some("https://example.test/potd.jpg".to_string()),
            url: None,
            meta: None,
        };
        let mut potd_feed = state();
        potd_feed.screen = Screen::Home;
        potd_feed.home = Loadable::ready(
            Feed {
                date: NaiveDate::from_ymd_opt(2026, 11, 5).unwrap(),
                sections: vec![
                    FeedSection {
                        kind: FeedKind::PictureOfTheDay,
                        items: vec![potd],
                    },
                    FeedSection {
                        kind: FeedKind::FeaturedArticle,
                        items: vec![item("Lead story that leads the feed")],
                    },
                ],
                fetched_at: 0,
                source: Source::Cache,
            },
            Source::Cache,
        );
        render("feed_picture_of_the_day_hero", &mut potd_feed);
    }
}
