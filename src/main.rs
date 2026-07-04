use std::env;
use std::fs;
use std::io::BufRead;
use std::io::BufReader;
use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, MouseButton,
    MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};

use ratatui::prelude::*;

use syntect::easy::HighlightLines;
use syntect::highlighting::Style as SynStyle;
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

type LineHighlights = Vec<(SynStyle, String)>;

struct FileContent {
    path: String,
    lines: Vec<LineHighlights>,
}

fn load_content_from_file(ss: &SyntaxSet, ts: &ThemeSet, path: impl AsRef<Path>) -> FileContent {
    let path_ref = path.as_ref();
    let syntax_language = ss
        .find_syntax_for_file(path_ref)
        .unwrap()
        .unwrap_or_else(|| ss.find_syntax_plain_text());
    let file = fs::File::open(path_ref).unwrap();
    let reader = BufReader::new(file);
    let mut highlighter = HighlightLines::new(syntax_language, &ts.themes["base16-mocha.dark"]);

    let lines: Vec<_> = reader
        .lines()
        .map(|read_res| match read_res {
            Ok(line) => highlighter
                .highlight_line(&line, ss)
                .unwrap()
                .into_iter()
                .map(|(style, span)| (style, span.to_string()))
                .collect(),
            Err(e) => vec![(SynStyle::default(), format!("Error reading file: {e}"))],
        })
        .collect();

    FileContent {
        path: path_ref.to_string_lossy().to_string(),
        lines,
    }
}

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();

    let files: Vec<_> = if args.is_empty() {
        let mut input = String::new();
        io::stdin().read_to_string(&mut input)?;

        // TODO: Support other line endings?
        let lines: Vec<_> = input
            .split_inclusive('\n')
            .map(|s| vec![(SynStyle::default(), s.to_string())])
            .collect();
        vec![FileContent {
            path: "stdin".to_string(),
            lines,
        }]
    } else {
        let ss = SyntaxSet::load_defaults_newlines();
        let ts = ThemeSet::load_defaults();
        args.iter()
            .map(|path| load_content_from_file(&ss, &ts, path))
            .collect()
    };

    // Each file occupies `n_lines + 2` rows (top border, content, bottom border).
    let mut offsets = Vec::with_capacity(files.len());
    let mut acc = 0;
    for file in &files {
        offsets.push(acc);
        acc += file.lines.len() + 2;
    }
    let total_rows = acc;

    let gutter_width = files.len().to_string().len();
    let line_num_width = files
        .iter()
        .map(|f| f.lines.len().to_string().len())
        .max()
        .unwrap_or(1);

    // Terminal setup.
    terminal::enable_raw_mode()?;

    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    run(
        &mut terminal,
        &files,
        &offsets,
        total_rows,
        gutter_width,
        line_num_width,
    )?;

    // Restore terminal upon exit
    terminal::disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    Ok(())
}

/// Given `row_idx`, which corresponds to visual rows, it finds the `file_idx` and scorresponding file row it is on.
fn row_to_file(row_idx: usize, file_visual_offsets: &[usize]) -> (usize, usize) {
    let file_idx = match file_visual_offsets.binary_search(&row_idx) {
        Ok(i) => i,
        Err(i) => i - 1,
    };
    (file_idx, row_idx - file_visual_offsets[file_idx])
}

fn syntect_to_ratatui_style(style: SynStyle) -> Style {
    Style::new().fg(Color::Rgb(
        style.foreground.r,
        style.foreground.g,
        style.foreground.b,
    ))
}

fn run(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    files: &[FileContent],
    file_visual_offsets: &[usize],
    total_rows: usize,
    gutter_width: usize,
    line_num_width: usize,
) -> io::Result<()> {
    const FILE_NUM_STYLE: Style = Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD);
    const BORDER_STYLE: Style = Style::new().fg(Color::Cyan);
    const LN_STYLE: Style = Style::new().fg(Color::DarkGray);

    let mut scroll = 0;

    loop {
        let size = terminal.size()?;
        let body_height = size.height.saturating_sub(1) as usize; // -1 for statusline
        let max_scroll = total_rows.saturating_sub(body_height);

        // Statusline display only.
        let current_file = {
            // -1 since `body_height` and `total_rows` are 1-indexed but need 0-indexed
            let bottom_row = (scroll + body_height)
                .saturating_sub(1)
                .min(total_rows.saturating_sub(1));
            let (file_idx, _) = row_to_file(bottom_row, file_visual_offsets);
            file_idx
        };

        terminal.draw(|frame| {
            let area = frame.area();
            let chunks = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).split(area);
            let content_area = chunks[0];
            let status_area = chunks[1];

            let height = content_area.height as usize;
            let total_width = content_area.width as usize;

            let ln_width = line_num_width + 1; // +1 padding space

            // Layout: `[gutter] [box]`
            let gutter_w = gutter_width + 1; // +1 padding space after file number
            let box_w = total_width.saturating_sub(gutter_w);
            let box_interior_w = box_w.saturating_sub(2); // -2 for border
            let max_content_w = box_interior_w.saturating_sub(ln_width + 2); // +2 left-right border padding

            // Walk the virtual rows from `scroll`, computing each line on-the-fly.
            let mut rendered_lines = Vec::with_capacity(height);

            let (mut file_idx, mut file_visual_row) = row_to_file(scroll, file_visual_offsets);
            let mut has_shown_file_num = false;

            // TODO: may break if terminal width is too short? check.
            for _ in 0..height {
                let file = &files[file_idx];
                let file_index = file_idx + 1;

                if file_visual_row == 0 {
                    // Don't want to render file number directly next to the top border if possible, since it looks uglier. No choice if it's empty.
                    let show_file = file.lines.is_empty() && !has_shown_file_num;
                    if show_file {
                        has_shown_file_num = true;
                    }

                    // Should use graphemes and also handle possible truncation for overly long paths... but nah, lazy
                    let title = format!(" {} ", file.path);
                    let title_len = title.chars().count();

                    // For the top border
                    let dash_count = box_interior_w.saturating_sub(title_len);
                    let left = dash_count / 2;
                    let right = dash_count - left;

                    let file_gutter = if show_file {
                        format!("{:>gutter_width$} ", file_index)
                    } else {
                        " ".repeat(gutter_w)
                    };

                    rendered_lines.push(Line::from(vec![
                        Span::styled(file_gutter, FILE_NUM_STYLE),
                        Span::styled(format!("┌{}", "─".repeat(left)), BORDER_STYLE),
                        Span::raw(title),
                        Span::styled(format!("{}┐", "─".repeat(right)), BORDER_STYLE),
                    ]));
                } else if file_visual_row <= file.lines.len() {
                    let show_file = !has_shown_file_num;
                    if show_file {
                        has_shown_file_num = true;
                    }

                    let file_gutter = if show_file {
                        format!("{:>gutter_width$} ", file_index)
                    } else {
                        " ".repeat(gutter_w)
                    };

                    // -1 to move from 1..=n to 0..n indexing systems
                    let highlights = &file.lines[file_visual_row - 1];
                    let mut content_spans: Vec<Span> = Vec::with_capacity(highlights.len());
                    let mut line_content_width_acc: usize = 0;

                    // Can't cheaply use lookahead for truncation since there are zero-width graphemes
                    // TODO: fast path if terminal window is too short to render even 1 column of content?
                    let mut prev_last_non_zero_width_grapheme_byte_idx = 0;
                    let mut prev_last_non_zero_span_idx: Option<usize> = None;
                    'outer: for (i, (style, text)) in highlights.iter().enumerate() {
                        let mut last_non_zero_width_grapheme_byte_idx = 0;
                        for (byte_start_idx, grapheme) in text.grapheme_indices(true) {
                            let w = UnicodeWidthStr::width(grapheme);

                            // Handle possible overflow by backtracking
                            if line_content_width_acc + w > max_content_w {
                                if last_non_zero_width_grapheme_byte_idx > 0 {
                                    let span = Span::styled(
                                        format!(
                                            "{}…",
                                            &text[..last_non_zero_width_grapheme_byte_idx]
                                        ),
                                        syntect_to_ratatui_style(*style),
                                    );
                                    content_spans.push(span);
                                } else {
                                    // The entire span doesn't fit. So we must go back to the previous span that had a non-zero width, if any!
                                    let Some(prev_last_non_zero_span) = prev_last_non_zero_span_idx
                                    else {
                                        break 'outer;
                                    };

                                    // In case previous spans were also somehow all zero-width.
                                    for _ in 0..(i - prev_last_non_zero_span).saturating_sub(1) {
                                        content_spans.pop();
                                    }

                                    let Some(prev_span) = content_spans.pop() else {
                                        break 'outer;
                                    };
                                    let content = format!(
                                        "{}…",
                                        &prev_span.content.as_ref()
                                            [..prev_last_non_zero_width_grapheme_byte_idx]
                                    );
                                    content_spans
                                        .push(prev_span.content(std::borrow::Cow::Owned(content)));

                                    break 'outer;
                                }
                                break 'outer;
                            }

                            if w > 0 {
                                last_non_zero_width_grapheme_byte_idx = byte_start_idx;
                            }
                            line_content_width_acc += w;
                        }

                        if last_non_zero_width_grapheme_byte_idx > 0 {
                            prev_last_non_zero_span_idx = Some(i);
                            prev_last_non_zero_width_grapheme_byte_idx =
                                last_non_zero_width_grapheme_byte_idx;
                        }

                        let span = Span::styled(text, syntect_to_ratatui_style(*style));
                        content_spans.push(span)
                    }

                    // Pad until right border
                    let pad = max_content_w.saturating_sub(line_content_width_acc);
                    content_spans.push(Span::raw(" ".repeat(pad)));

                    let mut line_spans = vec![
                        Span::styled(file_gutter, FILE_NUM_STYLE),
                        Span::styled("│ ", BORDER_STYLE),
                        Span::styled(format!("{:>line_num_width$} ", file_visual_row), LN_STYLE),
                    ];
                    line_spans.extend(content_spans);
                    line_spans.push(Span::styled(" │", BORDER_STYLE));

                    rendered_lines.push(Line::from(line_spans));
                } else {
                    // Render bottom border
                    let gutter = " ".repeat(gutter_w);
                    rendered_lines.push(Line::from(vec![
                        Span::raw(gutter),
                        Span::styled(format!("└{}┘", "─".repeat(box_interior_w)), BORDER_STYLE),
                    ]));
                }

                file_visual_row += 1;

                // Crossed into the next file.
                if file_visual_row > file.lines.len() + 1 {
                    if file_idx + 1 < files.len() {
                        file_idx += 1;
                        file_visual_row = 0;
                    } else {
                        // Past the last file; leave remaining rows blank.
                        break;
                    }
                    has_shown_file_num = false;
                }
            }

            frame.render_widget(Text::from(rendered_lines), content_area);

            // Statusline.
            let pct = ((scroll + body_height) * 100 / total_rows).min(100);
            let file_info = {
                let path = &files[current_file].path;
                format!("{}  |  {}/{}", path, current_file + 1, files.len())
            };
            let status_text = format!(
                " {}  |  {}/{} ({}%)  |  (q)uit ",
                file_info, scroll, max_scroll, pct,
            );
            let status = Text::raw(status_text).style(
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            );
            frame.render_widget(status, status_area);
        })?;

        // Loop/drain through all instant events to not waste cycles continuously re-rendering
        loop {
            // TODO: add gk to center the above file, and gj to center the below file
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    KeyCode::Down | KeyCode::Char('j') => {
                        scroll = scroll.saturating_add(1).min(max_scroll);
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        scroll = scroll.saturating_sub(1);
                    }
                    KeyCode::PageDown | KeyCode::Char(' ') => {
                        scroll = scroll.saturating_add(body_height).min(max_scroll);
                    }
                    KeyCode::PageUp => {
                        scroll = scroll.saturating_sub(body_height);
                    }
                    KeyCode::Home | KeyCode::Char('g') => scroll = 0,
                    KeyCode::End | KeyCode::Char('G') => scroll = max_scroll,
                    _ => {}
                },
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::ScrollUp => {
                        scroll = scroll.saturating_sub(5);
                    }
                    MouseEventKind::ScrollDown => {
                        scroll = scroll.saturating_add(5).min(max_scroll);
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if mouse.row as usize >= size.height as usize / 2 {
                            scroll = scroll.saturating_add(body_height).min(max_scroll);
                        } else {
                            scroll = scroll.saturating_sub(body_height);
                        }
                    }
                    _ => {}
                },
                Event::Resize(_, _) => {
                    scroll = scroll.min(max_scroll);
                }
                _ => {}
            }

            if !event::poll(Duration::ZERO)? {
                break;
            }
        }

        scroll = scroll.min(max_scroll);
    }
}
