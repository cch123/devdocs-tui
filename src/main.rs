use anyhow::Result;
use crossterm::{
    event::{self, Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind, EnableMouseCapture, DisableMouseCapture},
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
    ExecutableCommand,
};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    prelude::CrosstermBackend,
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
    Frame, Terminal,
};
use rusqlite::Connection;
use std::collections::HashMap;
use std::io::stdout;
use std::sync::Arc;
use tokio::sync::Mutex;

mod db;
mod devdocs;

struct App {
    db: Connection,
    client: reqwest::Client,
    data_dir: std::path::PathBuf,
    cache: HashMap<String, HashMap<String, String>>,

    // Data
    installed: Vec<db::InstalledDoc>,
    toc_entries: Vec<db::DocEntry>,
    toc_groups: Vec<(String, Vec<db::DocEntry>)>,
    toc_expanded: std::collections::HashSet<String>,
    search_results: Vec<db::DocEntry>,

    // UI state
    focus: Focus,
    ds_state: ListState,
    toc_state: ListState,
    toc_flat: Vec<TocRow>,
    content_scroll: u16,
    content_text: String,
    content_lines: Vec<String>,
    content_is_code: Vec<bool>,  // true if line is inside a code block
    search_input: String,
    last_input_time: std::time::Instant,
    active_slug: Option<String>,
    mode: Mode,
    status_msg: String,

    // Panel rects for mouse hit testing
    rect_docsets: Rect,
    rect_toc: Rect,
    rect_content: Rect,
    rect_search: Rect,

    // Download panel
    all_docs: Vec<devdocs::DocMeta>,
    dl_state: ListState,
    dl_filter: String,
    dl_filtered: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Docsets,
    Toc,
    Content,
    Search,
    Download,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Browse,
    Search,
}

#[derive(Clone)]
enum TocRow {
    Group(String),
    Entry(db::DocEntry),
}

impl App {
    fn new() -> Result<Self> {
        let data_dir = directories::ProjectDirs::from("com", "mydevdocs", "my-devdocs")
            .map(|d| d.data_dir().to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("./data"));
        std::fs::create_dir_all(&data_dir)?;

        let db_path = data_dir.join("devdocs.db");
        let conn = Connection::open(&db_path)?;
        db::init_db(&conn)?;

        let installed = db::get_installed_docs(&conn)?;

        let mut app = App {
            db: conn,
            client: reqwest::Client::builder()
                .user_agent("my-devdocs/0.1")
                .build()?,
            data_dir,
            cache: HashMap::new(),
            installed,
            toc_entries: vec![],
            toc_groups: vec![],
            toc_expanded: std::collections::HashSet::new(),
            search_results: vec![],
            focus: Focus::Search,
            ds_state: ListState::default(),
            toc_state: ListState::default(),
            toc_flat: vec![],
            content_scroll: 0,
            content_text: String::new(),
            content_lines: vec![],
            content_is_code: vec![],
            rect_docsets: Rect::default(),
            rect_toc: Rect::default(),
            rect_content: Rect::default(),
            rect_search: Rect::default(),
            search_input: String::new(),
            last_input_time: std::time::Instant::now(),
            active_slug: None,
            mode: Mode::Browse,
            status_msg: String::from("Type to search | ↑↓ navigate results | Enter open | 'd' download docsets | Tab switch panels | Ctrl+C quit"),
            all_docs: vec![],
            dl_state: ListState::default(),
            dl_filter: String::new(),
            dl_filtered: vec![],
        };

        if !app.installed.is_empty() {
            app.ds_state.select(Some(0));
            let slug = app.installed[0].slug.clone();
            app.select_docset(&slug);
        }

        Ok(app)
    }

    fn select_docset(&mut self, slug: &str) {
        self.active_slug = Some(slug.to_string());
        self.toc_entries = db::get_doc_entries(&self.db, slug).unwrap_or_default();
        self.build_toc_flat();
        self.toc_state.select(if self.toc_flat.is_empty() { None } else { Some(0) });
        self.mode = Mode::Browse;
    }

    fn build_toc_flat(&mut self) {
        let mut groups: Vec<(String, Vec<db::DocEntry>)> = vec![];
        let mut map: HashMap<String, usize> = HashMap::new();

        for e in &self.toc_entries {
            let t = if e.entry_type.is_empty() {
                "General".to_string()
            } else {
                e.entry_type.clone()
            };
            if let Some(&idx) = map.get(&t) {
                groups[idx].1.push(e.clone());
            } else {
                map.insert(t.clone(), groups.len());
                groups.push((t, vec![e.clone()]));
            }
        }

        self.toc_flat = vec![];
        for (name, entries) in &groups {
            let expanded = self.toc_expanded.contains(name);
            let arrow = if expanded { "\u{25BC}" } else { "\u{25B6}" };
            self.toc_flat.push(TocRow::Group(
                format!("{} {} ({})", arrow, name, entries.len()),
            ));
            if expanded {
                for e in entries {
                    self.toc_flat.push(TocRow::Entry(e.clone()));
                }
            }
        }
        self.toc_groups = groups;
    }

    fn ensure_cached(&mut self, slug: &str) -> Result<()> {
        if self.cache.contains_key(slug) {
            return Ok(());
        }
        let path = self.data_dir.join("docs").join(slug).join("db.json");
        if !path.exists() {
            anyhow::bail!("No local data for {}", slug);
        }
        let file = std::fs::File::open(&path)?;
        let reader = std::io::BufReader::new(file);
        let map: HashMap<String, String> = serde_json::from_reader(reader)?;
        self.cache.insert(slug.to_string(), map);
        Ok(())
    }

    fn load_content(&mut self, slug: &str, path: &str) {
        if let Err(e) = self.ensure_cached(slug) {
            self.content_text = format!("Error loading: {}", e);
            self.content_lines = vec![self.content_text.clone()];
            self.content_is_code = vec![false];
            self.content_scroll = 0;
            return;
        }

        let base_path = path.split('#').next().unwrap_or(path);
        let fragment = if path.contains('#') {
            path.split('#').nth(1).unwrap_or("").to_string()
        } else {
            String::new()
        };

        if let Some(doc) = self.cache.get(slug) {
            if let Some(html) = doc.get(base_path) {
                // Insert markers around <pre> blocks
                const CODE_START: &str = "\n\u{200B}CODE_BLOCK_START\u{200B}\n";
                const CODE_END: &str = "\n\u{200B}CODE_BLOCK_END\u{200B}\n";
                let marked_html = html
                    .replace("<pre", &format!("{}<pre", CODE_START))
                    .replace("</pre>", &format!("</pre>{}", CODE_END));

                let text = html2text::from_read(marked_html.as_bytes(), 100)
                    .unwrap_or_else(|_| html.to_string());

                // Parse lines and track code block regions
                let mut lines = Vec::new();
                let mut is_code = Vec::new();
                let mut in_code = false;
                for line in text.lines() {
                    if line.contains("\u{200B}CODE_BLOCK_START\u{200B}") {
                        in_code = true;
                        // Add a visual separator line
                        lines.push("┌─ code ─────────────────────────────────".to_string());
                        is_code.push(true);
                        continue;
                    }
                    if line.contains("\u{200B}CODE_BLOCK_END\u{200B}") {
                        lines.push("└────────────────────────────────────────".to_string());
                        is_code.push(true);
                        in_code = false;
                        continue;
                    }
                    lines.push(if in_code {
                        format!("│ {}", line)
                    } else {
                        line.to_string()
                    });
                    is_code.push(in_code);
                }
                self.content_lines = lines;
                self.content_is_code = is_code;
                self.content_text = text;

                // Find anchor position in rendered text
                if !fragment.is_empty() {
                    // e.g. "Printf" from "Printf", "method.push" -> "push"
                    let search_term = fragment
                        .rsplit('.')
                        .next()
                        .unwrap_or(&fragment);

                    let mut best_line = None;

                    // Priority 1: heading with exact word match (not substring)
                    // e.g. "## func Print" matches "Print" but not "Printing"
                    for (i, line) in self.content_lines.iter().enumerate() {
                        let trimmed = line.trim();
                        if (trimmed.starts_with('#') || trimmed.starts_with("**")
                            || trimmed.starts_with("func "))
                            && is_word_match(trimmed, search_term)
                        {
                            best_line = Some(i);
                            break;
                        }
                    }

                    // Priority 2: "func SearchTerm" or "def SearchTerm" anywhere
                    if best_line.is_none() {
                        for (i, line) in self.content_lines.iter().enumerate() {
                            if line.contains(&format!("func {}", search_term))
                                || line.contains(&format!("fn {}", search_term))
                                || line.contains(&format!("def {}", search_term))
                                || line.contains(&format!("class {}", search_term))
                            {
                                best_line = Some(i);
                                break;
                            }
                        }
                    }

                    // Priority 3: heading with exact word
                    if best_line.is_none() {
                        for (i, line) in self.content_lines.iter().enumerate() {
                            let trimmed = line.trim();
                            if (trimmed.starts_with('#') || trimmed.starts_with("**"))
                                && trimmed.contains(search_term)
                            {
                                // Check it's not just a substring (e.g. Print vs Printing)
                                if is_word_match(trimmed, search_term) {
                                    best_line = Some(i);
                                    break;
                                }
                            }
                        }
                    }

                    // Priority 4: any line with exact word match
                    if best_line.is_none() {
                        for (i, line) in self.content_lines.iter().enumerate() {
                            if is_word_match(line, search_term) {
                                best_line = Some(i);
                                break;
                            }
                        }
                    }

                    // Priority 5: substring fallback
                    if best_line.is_none() {
                        for (i, line) in self.content_lines.iter().enumerate() {
                            if line.contains(search_term) {
                                best_line = Some(i);
                                break;
                            }
                        }
                    }

                    self.content_scroll = best_line.unwrap_or(0) as u16;
                } else {
                    self.content_scroll = 0;
                }
                return;
            }
        }
        self.content_text = format!("Content not found: {}/{}", slug, path);
        self.content_lines = vec![self.content_text.clone()];
        self.content_is_code = vec![false];
        self.content_scroll = 0;
    }

    fn type_search_char(&mut self, c: char) {
        let now = std::time::Instant::now();
        if now.duration_since(self.last_input_time) > std::time::Duration::from_secs(2)
            && !self.search_input.is_empty()
        {
            self.search_input.clear();
        }
        self.last_input_time = now;
        self.search_input.push(c);
        self.focus = Focus::Search;
        self.do_search();
    }

    fn do_search(&mut self) {
        if self.search_input.is_empty() {
            self.mode = Mode::Browse;
            if let Some(slug) = self.active_slug.clone() {
                self.select_docset(&slug);
            }
            return;
        }

        // Check for "docname:" pattern to switch docset scope
        if self.search_input.ends_with(':') {
            let prefix = self.search_input.trim_end_matches(':').to_lowercase();
            // Find matching installed docset (case-insensitive)
            let found = self.installed.iter().enumerate().find(|(_, d)| {
                d.slug.to_lowercase() == prefix || d.name.to_lowercase() == prefix
            });
            if let Some((idx, doc)) = found {
                let slug = doc.slug.clone();
                self.search_input.clear();
                self.ds_state.select(Some(idx));
                self.select_docset(&slug);
                self.status_msg = format!("Switched to {}", slug);
                return;
            }
        }

        self.mode = Mode::Search;
        let scope = self.active_slug.as_deref();
        self.search_results = db::search_entries(&self.db, &self.search_input, scope)
            .unwrap_or_default();

        self.toc_flat = self
            .search_results
            .iter()
            .map(|e| TocRow::Entry(e.clone()))
            .collect();
        self.toc_state.select(if self.toc_flat.is_empty() {
            None
        } else {
            Some(0)
        });
    }

    fn refresh_installed(&mut self) {
        self.installed = db::get_installed_docs(&self.db).unwrap_or_default();
    }

    fn update_dl_filter(&mut self) {
        let f = self.dl_filter.to_lowercase();
        self.dl_filtered = if f.is_empty() {
            (0..self.all_docs.len()).collect()
        } else {
            self.all_docs
                .iter()
                .enumerate()
                .filter(|(_, d)| {
                    d.name.to_lowercase().contains(&f) || d.slug.to_lowercase().contains(&f)
                })
                .map(|(i, _)| i)
                .collect()
        };
        self.dl_state.select(if self.dl_filtered.is_empty() {
            None
        } else {
            Some(0)
        });
    }
}

/// Style a markdown-like line for TUI rendering
fn style_line(line: &str) -> Line<'_> {
    let trimmed = line.trim_start();

    // Headings: # ## ### etc
    if trimmed.starts_with("# ") {
        return Line::from(Span::styled(
            line,
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if trimmed.starts_with("## ") {
        return Line::from(Span::styled(
            line,
            Style::default()
                .fg(Color::Blue)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if trimmed.starts_with("### ") || trimmed.starts_with("#### ") {
        return Line::from(Span::styled(
            line,
            Style::default()
                .fg(Color::Magenta)
                .add_modifier(Modifier::BOLD),
        ));
    }

    // Horizontal rules
    if trimmed == "---" || trimmed == "***" || trimmed == "━━━" {
        return Line::from(Span::styled(
            "────────────────────────────────────────────────",
            Style::default().fg(Color::DarkGray),
        ));
    }

    // List items
    if trimmed.starts_with("* ") || trimmed.starts_with("- ") {
        let indent = line.len() - trimmed.len();
        let mut spans = vec![];
        if indent > 0 {
            spans.push(Span::raw(&line[..indent]));
        }
        spans.push(Span::styled("• ", Style::default().fg(Color::Cyan)));
        let rest = &trimmed[2..];
        spans.extend(style_inline(rest));
        return Line::from(spans);
    }

    // Numbered list
    if let Some(pos) = trimmed.find(". ") {
        if pos <= 3 && trimmed[..pos].chars().all(|c| c.is_ascii_digit()) {
            let indent = line.len() - trimmed.len();
            let mut spans = vec![];
            if indent > 0 {
                spans.push(Span::raw(&line[..indent]));
            }
            spans.push(Span::styled(
                &trimmed[..pos + 2],
                Style::default().fg(Color::Cyan),
            ));
            spans.extend(style_inline(&trimmed[pos + 2..]));
            return Line::from(spans);
        }
    }

    // Table borders
    if trimmed.starts_with("┌") || trimmed.starts_with("├") || trimmed.starts_with("└")
        || trimmed.starts_with("│") || trimmed.starts_with("+--") || trimmed.starts_with("|--")
    {
        return Line::from(Span::styled(line, Style::default().fg(Color::DarkGray)));
    }

    // Blockquote
    if trimmed.starts_with("> ") {
        return Line::from(Span::styled(
            line,
            Style::default().fg(Color::Yellow),
        ));
    }

    // Regular line with inline styling
    Line::from(style_inline(line))
}

/// Parse inline markdown: `code`, **bold**, [links][n]
fn style_inline(text: &str) -> Vec<Span<'_>> {
    let mut spans = Vec::new();
    let mut pos = 0;
    let bytes = text.as_bytes();
    let len = bytes.len();

    while pos < len {
        // Inline code: `...`
        if bytes[pos] == b'`' {
            let start = pos + 1;
            if let Some(end) = text[start..].find('`') {
                let code_end = start + end;
                spans.push(Span::styled(
                    &text[pos..=code_end],
                    Style::default().fg(Color::Green),
                ));
                pos = code_end + 1;
                continue;
            }
        }

        // Bold: **...**
        if pos + 1 < len && bytes[pos] == b'*' && bytes[pos + 1] == b'*' {
            let start = pos + 2;
            if let Some(end) = text[start..].find("**") {
                let bold_end = start + end;
                spans.push(Span::styled(
                    &text[start..bold_end],
                    Style::default().add_modifier(Modifier::BOLD),
                ));
                pos = bold_end + 2;
                continue;
            }
        }

        // Link reference: [text][n]
        if bytes[pos] == b'[' {
            let start = pos + 1;
            if let Some(bracket_end) = text[start..].find(']') {
                let text_end = start + bracket_end;
                let after = text_end + 1;
                if after < len && bytes[after] == b'[' {
                    if let Some(ref_end) = text[after + 1..].find(']') {
                        // It's a [text][n] reference link
                        spans.push(Span::styled(
                            &text[start..text_end],
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::UNDERLINED),
                        ));
                        pos = after + 1 + ref_end + 1;
                        continue;
                    }
                }
            }
        }

        // Regular character - accumulate plain text
        let plain_start = pos;
        while pos < len
            && bytes[pos] != b'`'
            && bytes[pos] != b'['
            && !(pos + 1 < len && bytes[pos] == b'*' && bytes[pos + 1] == b'*')
        {
            pos += 1;
        }
        if pos > plain_start {
            spans.push(Span::raw(&text[plain_start..pos]));
        }
        if pos == plain_start {
            // Avoid infinite loop - just consume the char
            spans.push(Span::raw(&text[pos..pos + 1]));
            pos += 1;
        }
    }

    spans
}

fn draw(f: &mut Frame, app: &mut App) {
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(0), Constraint::Length(1)])
        .split(f.area());

    // Search bar
    let search_style = if app.focus == Focus::Search {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default().fg(Color::White)
    };
    let search_block = Block::default()
        .borders(Borders::ALL)
        .border_style(if app.focus == Focus::Search {
            Style::default().fg(Color::Yellow)
        } else {
            Style::default().fg(Color::DarkGray)
        })
        .title(if let Some(ref s) = app.active_slug {
            format!(" Search [{}] ", s)
        } else {
            " Search ".to_string()
        });
    let search_text = Paragraph::new(app.search_input.as_str())
        .style(search_style)
        .block(search_block);
    f.render_widget(search_text, outer[0]);
    app.rect_search = outer[0];

    // Main area: 3 columns
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(22),
            Constraint::Length(36),
            Constraint::Min(40),
        ])
        .split(outer[1]);

    // Docsets panel
    let ds_items: Vec<ListItem> = app
        .installed
        .iter()
        .map(|d| {
            let label = if let Some(ref v) = d.version {
                if v.is_empty() {
                    d.name.clone()
                } else {
                    format!("{} {}", d.name, v)
                }
            } else {
                d.name.clone()
            };
            ListItem::new(label)
        })
        .collect();

    let ds_block = Block::default()
        .borders(Borders::ALL)
        .border_style(if app.focus == Focus::Docsets {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default().fg(Color::DarkGray)
        })
        .title(" Docsets ");
    let ds_list = List::new(ds_items)
        .block(ds_block)
        .highlight_style(
            Style::default()
                .bg(Color::Blue)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("> ");
    f.render_stateful_widget(ds_list, cols[0], &mut app.ds_state);
    app.rect_docsets = cols[0];

    // TOC panel
    let toc_title = if app.mode == Mode::Search {
        format!(" Results ({}) ", app.search_results.len())
    } else if let Some(ref s) = app.active_slug {
        format!(" {} ", s)
    } else {
        " TOC ".to_string()
    };

    let toc_items: Vec<ListItem> = app
        .toc_flat
        .iter()
        .map(|row| match row {
            TocRow::Group(name) => ListItem::new(Line::from(Span::styled(
                name.clone(),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ))),
            TocRow::Entry(e) => {
                if app.mode == Mode::Search {
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            format!("[{}] ", e.doc_slug),
                            Style::default().fg(Color::DarkGray),
                        ),
                        Span::raw(&e.name),
                    ]))
                } else {
                    ListItem::new(format!("  {}", e.name))
                }
            }
        })
        .collect();

    let toc_block = Block::default()
        .borders(Borders::ALL)
        .border_style(if app.focus == Focus::Toc {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default().fg(Color::DarkGray)
        })
        .title(toc_title);
    let toc_list = List::new(toc_items)
        .block(toc_block)
        .highlight_style(
            Style::default()
                .bg(Color::Blue)
                .fg(Color::White),
        )
        .highlight_symbol("> ");
    f.render_stateful_widget(toc_list, cols[1], &mut app.toc_state);
    app.rect_toc = cols[1];

    // Content panel
    let content_block = Block::default()
        .borders(Borders::ALL)
        .border_style(if app.focus == Focus::Content {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default().fg(Color::DarkGray)
        })
        .title(" Content ");

    let content_text = if app.content_lines.is_empty() {
        Text::from("Select an entry to view documentation\n\n  / = search  |  Tab = switch panel  |  d = download  |  q = quit")
    } else {
        let skip = app.content_scroll as usize;
        let visible: Vec<Line> = app
            .content_lines
            .iter()
            .enumerate()
            .skip(skip)
            .map(|(i, l)| {
                let is_code = app.content_is_code.get(i).copied().unwrap_or(false);
                if is_code {
                    Line::from(Span::styled(
                        l.as_str(),
                        Style::default().fg(Color::Green),
                    ))
                } else {
                    style_line(l)
                }
            })
            .collect();
        Text::from(visible)
    };

    let content = Paragraph::new(content_text)
        .block(content_block)
        .wrap(Wrap { trim: false });
    f.render_widget(content, cols[2]);
    app.rect_content = cols[2];

    // Status bar
    let status = Paragraph::new(app.status_msg.as_str())
        .style(Style::default().fg(Color::DarkGray));
    f.render_widget(status, outer[2]);

    // Download overlay
    if app.focus == Focus::Download {
        let area = centered_rect(60, 70, f.area());
        f.render_widget(Clear, area);

        let dl_layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(0)])
            .split(area);

        // Filter input
        let filter_block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Yellow))
            .title(" Download Docsets (type to filter, Enter=install, Esc=close) ");
        let filter = Paragraph::new(app.dl_filter.as_str())
            .style(Style::default().fg(Color::Yellow))
            .block(filter_block);
        f.render_widget(filter, dl_layout[0]);

        // Doc list
        let installed_slugs: std::collections::HashSet<&str> =
            app.installed.iter().map(|d| d.slug.as_str()).collect();

        let dl_items: Vec<ListItem> = app
            .dl_filtered
            .iter()
            .map(|&i| {
                let d = &app.all_docs[i];
                let installed = installed_slugs.contains(d.slug.as_str());
                let marker = if installed { "[installed] " } else { "" };
                let style = if installed {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default()
                };
                ListItem::new(format!(
                    "{}{} {}",
                    marker,
                    d.name,
                    d.version.as_deref().unwrap_or("")
                ))
                .style(style)
            })
            .collect();

        let dl_block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray));
        let dl_list = List::new(dl_items)
            .block(dl_block)
            .highlight_style(
                Style::default()
                    .bg(Color::Blue)
                    .fg(Color::White),
            )
            .highlight_symbol("> ");
        f.render_stateful_widget(dl_list, dl_layout[1], &mut app.dl_state);
    }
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

/// Check if `term` appears as a whole word in `text`
fn is_word_match(text: &str, term: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = text[start..].find(term) {
        let abs_pos = start + pos;
        let before_ok = abs_pos == 0
            || !text.as_bytes()[abs_pos - 1].is_ascii_alphanumeric();
        let after_pos = abs_pos + term.len();
        let after_ok = after_pos >= text.len()
            || !text.as_bytes()[after_pos].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = abs_pos + 1;
        if start >= text.len() {
            break;
        }
    }
    false
}

fn in_rect(x: u16, y: u16, r: Rect) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

fn load_selected_entry(app: &mut App) {
    if let Some(sel) = app.toc_state.selected() {
        if sel < app.toc_flat.len() {
            if let TocRow::Entry(ref e) = app.toc_flat[sel] {
                let slug = e.doc_slug.clone();
                let path = e.path.clone();
                app.load_content(&slug, &path);
            }
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut app = App::new()?;

    enable_raw_mode()?;
    stdout().execute(EnterAlternateScreen)?;
    stdout().execute(EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout());
    let mut terminal = Terminal::new(backend)?;

    loop {
        terminal.draw(|f| draw(f, &mut app))?;

        if event::poll(std::time::Duration::from_millis(50))? {
            let ev = event::read()?;

            // Mouse events
            if let Event::Mouse(mouse) = ev {
                let x = mouse.column;
                let y = mouse.row;

                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        // Determine which panel was clicked
                        if in_rect(x, y, app.rect_search) {
                            app.focus = Focus::Search;
                        } else if in_rect(x, y, app.rect_docsets) {
                            app.focus = Focus::Docsets;
                            // Select the clicked docset (account for border)
                            let row = (y.saturating_sub(app.rect_docsets.y + 2)) as usize;
                            if row < app.installed.len() {
                                app.ds_state.select(Some(row));
                                let slug = app.installed[row].slug.clone();
                                app.select_docset(&slug);
                            }
                        } else if in_rect(x, y, app.rect_toc) {
                            app.focus = Focus::Toc;
                            let row = (y.saturating_sub(app.rect_toc.y + 2)) as usize;
                            if row < app.toc_flat.len() {
                                // Account for scroll offset in toc list
                                let offset = app.toc_state.offset();
                                let idx = offset + row;
                                if idx < app.toc_flat.len() {
                                    app.toc_state.select(Some(idx));
                                    match app.toc_flat[idx].clone() {
                                        TocRow::Entry(e) => {
                                            app.load_content(&e.doc_slug, &e.path);
                                        }
                                        TocRow::Group(_) => {
                                            // Toggle group on click
                                            let mut flat_idx = 0;
                                            for (name, entries) in &app.toc_groups {
                                                if flat_idx == idx {
                                                    if app.toc_expanded.contains(name) {
                                                        app.toc_expanded.remove(name);
                                                    } else {
                                                        app.toc_expanded.insert(name.clone());
                                                    }
                                                    app.build_toc_flat();
                                                    app.toc_state.select(Some(flat_idx));
                                                    break;
                                                }
                                                flat_idx += 1;
                                                if app.toc_expanded.contains(name) {
                                                    flat_idx += entries.len();
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        } else if in_rect(x, y, app.rect_content) {
                            app.focus = Focus::Content;
                        }
                    }
                    MouseEventKind::ScrollDown => {
                        if in_rect(x, y, app.rect_content) {
                            if (app.content_scroll as usize) < app.content_lines.len().saturating_sub(1) {
                                app.content_scroll = (app.content_scroll + 3)
                                    .min(app.content_lines.len().saturating_sub(1) as u16);
                            }
                        } else if in_rect(x, y, app.rect_toc) {
                            if let Some(sel) = app.toc_state.selected() {
                                let new = (sel + 3).min(app.toc_flat.len().saturating_sub(1));
                                app.toc_state.select(Some(new));
                            }
                        } else if in_rect(x, y, app.rect_docsets) {
                            if let Some(sel) = app.ds_state.selected() {
                                let new = (sel + 1).min(app.installed.len().saturating_sub(1));
                                app.ds_state.select(Some(new));
                                let slug = app.installed[new].slug.clone();
                                app.select_docset(&slug);
                            }
                        }
                    }
                    MouseEventKind::ScrollUp => {
                        if in_rect(x, y, app.rect_content) {
                            app.content_scroll = app.content_scroll.saturating_sub(3);
                        } else if in_rect(x, y, app.rect_toc) {
                            if let Some(sel) = app.toc_state.selected() {
                                app.toc_state.select(Some(sel.saturating_sub(3)));
                            }
                        } else if in_rect(x, y, app.rect_docsets) {
                            if let Some(sel) = app.ds_state.selected() {
                                if sel > 0 {
                                    app.ds_state.select(Some(sel - 1));
                                    let slug = app.installed[sel - 1].slug.clone();
                                    app.select_docset(&slug);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }

            if let Event::Key(key) = ev {
                // Global: Ctrl+C always quits
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c')
                {
                    break;
                }

                // Download overlay has its own key handling
                if app.focus == Focus::Download {
                    match key.code {
                        KeyCode::Esc => {
                            app.focus = Focus::Search;
                        }
                        KeyCode::Char(c) => {
                            app.dl_filter.push(c);
                            app.update_dl_filter();
                        }
                        KeyCode::Backspace => {
                            app.dl_filter.pop();
                            app.update_dl_filter();
                        }
                        KeyCode::Down => {
                            if let Some(sel) = app.dl_state.selected() {
                                if sel + 1 < app.dl_filtered.len() {
                                    app.dl_state.select(Some(sel + 1));
                                }
                            }
                        }
                        KeyCode::Up => {
                            if let Some(sel) = app.dl_state.selected() {
                                if sel > 0 {
                                    app.dl_state.select(Some(sel - 1));
                                }
                            }
                        }
                        KeyCode::Enter => {
                            if let Some(sel) = app.dl_state.selected() {
                                if sel < app.dl_filtered.len() {
                                    let idx = app.dl_filtered[sel];
                                    let slug = app.all_docs[idx].slug.clone();
                                    app.status_msg = format!("Installing {}...", slug);
                                    terminal.draw(|f| draw(f, &mut app))?;
                                    let client = app.client.clone();
                                    let data_dir = app.data_dir.clone();
                                    let db_path = data_dir.join("devdocs.db");
                                    let conn = Connection::open(&db_path)?;
                                    let db_arc = Arc::new(Mutex::new(conn));
                                    match devdocs::install_doc(&client, &db_arc, &data_dir, &slug).await {
                                        Ok(_) => {
                                            app.status_msg = format!("Installed {} successfully!", slug);
                                            app.refresh_installed();
                                            app.update_dl_filter();
                                        }
                                        Err(e) => {
                                            app.status_msg = format!("Failed to install {}: {}", slug, e);
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                } else {
                // Normal mode: unified key handling
                // Ctrl+D opens download panel from anywhere
                match key.code {
                    KeyCode::Esc => {
                        if app.focus == Focus::Content {
                            // Content -> back to results list, keep search
                            app.focus = Focus::Toc;
                        } else if !app.search_input.is_empty() {
                            // Clear search, go back to browse mode
                            app.search_input.clear();
                            app.focus = Focus::Search;
                            if let Some(slug) = app.active_slug.clone() {
                                app.select_docset(&slug);
                            }
                        }
                    }
                    // Arrow up/down: navigate TOC/results list
                    KeyCode::Down => {
                        if app.focus == Focus::Content {
                            if (app.content_scroll as usize) < app.content_lines.len().saturating_sub(1) {
                                app.content_scroll += 1;
                            }
                        } else if app.focus == Focus::Docsets {
                            if let Some(sel) = app.ds_state.selected() {
                                if sel + 1 < app.installed.len() {
                                    app.ds_state.select(Some(sel + 1));
                                    let slug = app.installed[sel + 1].slug.clone();
                                    app.select_docset(&slug);
                                }
                            } else if !app.installed.is_empty() {
                                app.ds_state.select(Some(0));
                                let slug = app.installed[0].slug.clone();
                                app.select_docset(&slug);
                            }
                        } else {
                            // Search or Toc: navigate results
                            app.focus = Focus::Toc;
                            if let Some(sel) = app.toc_state.selected() {
                                if sel + 1 < app.toc_flat.len() {
                                    app.toc_state.select(Some(sel + 1));
                                }
                            } else if !app.toc_flat.is_empty() {
                                app.toc_state.select(Some(0));
                            }
                            load_selected_entry(&mut app);
                        }
                    }
                    KeyCode::Up => {
                        if app.focus == Focus::Content {
                            app.content_scroll = app.content_scroll.saturating_sub(1);
                        } else if app.focus == Focus::Docsets {
                            if let Some(sel) = app.ds_state.selected() {
                                if sel > 0 {
                                    app.ds_state.select(Some(sel - 1));
                                    let slug = app.installed[sel - 1].slug.clone();
                                    app.select_docset(&slug);
                                }
                            }
                        } else {
                            app.focus = Focus::Toc;
                            if let Some(sel) = app.toc_state.selected() {
                                if sel > 0 {
                                    app.toc_state.select(Some(sel - 1));
                                }
                            }
                            load_selected_entry(&mut app);
                        }
                    }
                    // Enter: open selected entry, or if in search focus, also search
                    KeyCode::Enter => {
                        if app.focus == Focus::Docsets {
                            // Switch focus to TOC/Results
                            app.focus = Focus::Toc;
                            if !app.toc_flat.is_empty() && app.toc_state.selected().is_none() {
                                app.toc_state.select(Some(0));
                            }
                        } else if let Some(sel) = app.toc_state.selected() {
                            if sel < app.toc_flat.len() {
                                match app.toc_flat[sel].clone() {
                                    TocRow::Entry(e) => {
                                        app.load_content(&e.doc_slug, &e.path);
                                        app.focus = Focus::Content;
                                    }
                                    TocRow::Group(_) => {
                                        // Toggle group expand/collapse
                                        // Find the actual group name from toc_groups
                                        let mut flat_idx = 0;
                                        for (name, entries) in &app.toc_groups {
                                            if flat_idx == sel {
                                                if app.toc_expanded.contains(name) {
                                                    app.toc_expanded.remove(name);
                                                } else {
                                                    app.toc_expanded.insert(name.clone());
                                                }
                                                app.build_toc_flat();
                                                app.toc_state.select(Some(flat_idx));
                                                break;
                                            }
                                            flat_idx += 1;
                                            if app.toc_expanded.contains(name) {
                                                flat_idx += entries.len();
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // Tab: cycle focus Content -> Search -> Toc -> Content
                    KeyCode::Tab => {
                        app.focus = match app.focus {
                            Focus::Search => Focus::Toc,
                            Focus::Toc => Focus::Content,
                            Focus::Content => Focus::Docsets,
                            Focus::Docsets => Focus::Search,
                            Focus::Download => Focus::Search,
                        };
                    }
                    KeyCode::BackTab => {
                        app.focus = match app.focus {
                            Focus::Search => Focus::Docsets,
                            Focus::Docsets => Focus::Content,
                            Focus::Content => Focus::Toc,
                            Focus::Toc => Focus::Search,
                            Focus::Download => Focus::Search,
                        };
                    }
                    // Content scrolling
                    KeyCode::PageDown => {
                        if app.focus == Focus::Content {
                            app.content_scroll = (app.content_scroll + 20)
                                .min(app.content_lines.len().saturating_sub(1) as u16);
                        }
                    }
                    KeyCode::PageUp => {
                        if app.focus == Focus::Content {
                            app.content_scroll = app.content_scroll.saturating_sub(20);
                        }
                    }
                    // Left/Right: switch between Docsets <-> TOC <-> Content
                    KeyCode::Left => {
                        app.focus = match app.focus {
                            Focus::Content => Focus::Toc,
                            Focus::Toc => Focus::Docsets,
                            Focus::Docsets => Focus::Docsets,
                            Focus::Search => Focus::Docsets,
                            Focus::Download => Focus::Download,
                        };
                    }
                    KeyCode::Right => {
                        app.focus = match app.focus {
                            Focus::Docsets => Focus::Toc,
                            Focus::Toc => Focus::Content,
                            Focus::Content => Focus::Content,
                            Focus::Search => Focus::Toc,
                            Focus::Download => Focus::Download,
                        };
                    }
                    // Any printable char: type into search
                    KeyCode::Char(c) => {
                        if app.focus == Focus::Content {
                            // Special keys in content mode
                            match c {
                                'q' => break,
                                'j' => {
                                    if (app.content_scroll as usize) < app.content_lines.len().saturating_sub(1) {
                                        app.content_scroll += 1;
                                    }
                                }
                                'k' => {
                                    app.content_scroll = app.content_scroll.saturating_sub(1);
                                }
                                ' ' => {
                                    app.content_scroll = (app.content_scroll + 20)
                                        .min(app.content_lines.len().saturating_sub(1) as u16);
                                }
                                'd' => {
                                    // Open download panel
                                    app.focus = Focus::Download;
                                    if app.all_docs.is_empty() {
                                        app.status_msg = "Loading available docsets...".into();
                                        terminal.draw(|f| draw(f, &mut app))?;
                                        match devdocs::fetch_all_docs(&app.client, &app.data_dir).await {
                                            Ok(docs) => { app.all_docs = docs; app.update_dl_filter(); }
                                            Err(e) => { app.status_msg = format!("Failed: {}", e); app.focus = Focus::Search; }
                                        }
                                    } else { app.dl_filter.clear(); app.update_dl_filter(); }
                                }
                                _ => {
                                    app.type_search_char(c);
                                }
                            }
                        } else if app.focus == Focus::Docsets {
                            match c {
                                'q' => break,
                                'd' => {
                                    app.focus = Focus::Download;
                                    if app.all_docs.is_empty() {
                                        app.status_msg = "Loading available docsets...".into();
                                        terminal.draw(|f| draw(f, &mut app))?;
                                        match devdocs::fetch_all_docs(&app.client, &app.data_dir).await {
                                            Ok(docs) => { app.all_docs = docs; app.update_dl_filter(); }
                                            Err(e) => { app.status_msg = format!("Failed: {}", e); app.focus = Focus::Search; }
                                        }
                                    } else { app.dl_filter.clear(); app.update_dl_filter(); }
                                }
                                _ => {
                                    // Start typing -> search
                                    app.focus = Focus::Search;
                                    app.search_input.push(c);
                                    app.do_search();
                                }
                            }
                        } else {
                            app.type_search_char(c);
                        }
                    }
                    KeyCode::Backspace => {
                        app.focus = Focus::Search;
                        app.search_input.pop();
                        app.do_search();
                    }
                    _ => {}
                }
                } // end normal mode
            }
        }
    }

    stdout().execute(DisableMouseCapture)?;
    disable_raw_mode()?;
    stdout().execute(LeaveAlternateScreen)?;
    Ok(())
}
