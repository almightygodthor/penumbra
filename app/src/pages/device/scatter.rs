/*
    SPDX-License-Identifier: AGPL-3.0-or-later
    SPDX-FileCopyrightText: 2026 Shomy
*/

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block,
    BorderType,
    Borders,
    Clear,
    List,
    ListItem,
    ListState,
    Padding,
    Paragraph,
    StatefulWidgetRef,
    Widget,
    Wrap,
};

use super::actions::load_scatter_review;
use crate::components::RectExt;
use crate::themes::Theme;

pub enum ScatterPickerResult {
    Selected(PathBuf),
    Cancelled,
    Pending,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PickerMode {
    Detected,
    Browse,
}

#[derive(Clone, Debug)]
struct ScatterCandidate {
    path: PathBuf,
    name: String,
    parent_dir: String,
    found_count: usize,
    image_count: usize,
}

#[derive(Clone, Debug)]
enum BrowseEntry {
    Parent,
    Dir { name: String, path: PathBuf },
    Xml { name: String, path: PathBuf },
}

impl BrowseEntry {
    fn label(&self) -> String {
        match self {
            Self::Parent => "../".into(),
            Self::Dir { name, .. } => format!("{name}/"),
            Self::Xml { name, .. } => name.clone(),
        }
    }

    fn search_name(&self) -> Option<&str> {
        match self {
            Self::Parent => None,
            Self::Dir { name, .. } | Self::Xml { name, .. } => Some(name.as_str()),
        }
    }
}

pub struct ScatterPicker {
    mode: PickerMode,
    cwd: PathBuf,
    drive_select: bool,
    detected: Vec<ScatterCandidate>,
    detected_idx: usize,
    detected_state: ListState,
    entries: Vec<BrowseEntry>,
    browse_state: ListState,
    search_buffer: String,
    last_input_time: Instant,
    status_note: Option<String>,
}

impl ScatterPicker {
    const ELAPSED_MAX: Duration = Duration::from_millis(500);
    const MAX_SCAN_DEPTH: usize = 2;
    const MAX_SCAN_DIRS: usize = 128;
    const MAX_SCATTER_BYTES: u64 = 8 * 1024 * 1024;

    pub fn open() -> Self {
        let cwd = initial_browse_dir();
        let detected = detect_default_scatter(&cwd);
        let mode = if detected.is_empty() { PickerMode::Browse } else { PickerMode::Detected };
        let entries = list_dir_entries(&cwd);

        let mut detected_state = ListState::default();
        if !detected.is_empty() {
            detected_state.select(Some(0));
        }

        let mut browse_state = ListState::default();
        if !entries.is_empty() {
            browse_state.select(Some(0));
        }

        Self {
            mode,
            cwd,
            drive_select: false,
            detected,
            detected_idx: 0,
            detected_state,
            entries,
            browse_state,
            search_buffer: String::new(),
            last_input_time: Instant::now(),
            status_note: None,
        }
    }

    pub const fn hints(&self) -> &'static str {
        match self.mode {
            PickerMode::Detected => {
                "[↑/↓] Select • [Enter] Open • [B] Browse • [R] Rescan • [Esc] Back"
            }
            PickerMode::Browse if self.detected.is_empty() => {
                "[↑/↓] Nav • [Enter] Open • [Space] Scan XMLs • [Backspace] Up • [Esc] Back"
            }
            PickerMode::Browse => {
                "[↑/↓] Nav • [Enter] Open • [Space] Scan XMLs • [Tab] Detected • [Esc] Back"
            }
        }
    }

    pub fn handle_key_event(&mut self, key: KeyEvent) -> ScatterPickerResult {
        if key.code == KeyCode::Esc {
            return ScatterPickerResult::Cancelled;
        }

        match self.mode {
            PickerMode::Detected => self.handle_detected_key(key),
            PickerMode::Browse => self.handle_browse_key(key),
        }
    }

    fn handle_detected_key(&mut self, key: KeyEvent) -> ScatterPickerResult {
        let total = self.detected.len() + 1;
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.detected_idx = if self.detected_idx == 0 {
                    total - 1
                } else {
                    self.detected_idx - 1
                };
                self.sync_detected_state();
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.detected_idx =
                    if self.detected_idx + 1 >= total { 0 } else { self.detected_idx + 1 };
                self.sync_detected_state();
            }
            KeyCode::PageUp => {
                self.detected_idx = self.detected_idx.saturating_sub(5);
                self.sync_detected_state();
            }
            KeyCode::PageDown => {
                self.detected_idx = (self.detected_idx + 5).min(total - 1);
                self.sync_detected_state();
            }
            KeyCode::Char('b') | KeyCode::Char('B') | KeyCode::Tab => {
                self.mode = PickerMode::Browse;
                self.status_note = None;
            }
            KeyCode::Char('r') | KeyCode::Char('R') => {
                self.detected = detect_default_scatter(&self.cwd);
                self.detected_idx = 0;
                self.sync_detected_state();
                if self.detected.is_empty() {
                    self.mode = PickerMode::Browse;
                    self.status_note = Some("No scatter .xml files found nearby.".into());
                } else {
                    self.status_note = None;
                }
            }
            KeyCode::Enter => {
                if let Some(candidate) = self.detected.get(self.detected_idx) {
                    return ScatterPickerResult::Selected(candidate.path.clone());
                }
                self.mode = PickerMode::Browse;
                self.status_note = None;
            }
            _ => {}
        }

        ScatterPickerResult::Pending
    }

    fn sync_detected_state(&mut self) {
        let selected = (self.detected_idx < self.detected.len()).then_some(self.detected_idx);
        self.detected_state.select(selected);
    }

    fn handle_browse_key(&mut self, key: KeyEvent) -> ScatterPickerResult {
        match key.code {
            KeyCode::Up => self.move_browse_selection(-1),
            KeyCode::Down => self.move_browse_selection(1),
            KeyCode::PageUp => self.move_browse_selection(-5),
            KeyCode::PageDown => self.move_browse_selection(5),
            KeyCode::Tab if !self.detected.is_empty() => {
                self.mode = PickerMode::Detected;
                self.status_note = None;
            }
            KeyCode::Backspace => {
                self.go_parent();
            }
            KeyCode::Char(' ') => {
                self.scan_selected_or_cwd();
            }
            KeyCode::Enter => {
                let Some(idx) = self.browse_state.selected() else {
                    return ScatterPickerResult::Pending;
                };
                let Some(entry) = self.entries.get(idx).cloned() else {
                    return ScatterPickerResult::Pending;
                };
                match entry {
                    BrowseEntry::Parent => self.go_parent(),
                    BrowseEntry::Dir { path, .. } => self.open_dir(path),
                    BrowseEntry::Xml { path, .. } => return ScatterPickerResult::Selected(path),
                }
            }
            KeyCode::Char(c) => {
                if self.last_input_time.elapsed() > Self::ELAPSED_MAX {
                    self.search_buffer.clear();
                }
                self.search_buffer.push(c);
                self.last_input_time = Instant::now();
                self.jump_to_matching();
            }
            _ => {}
        }

        ScatterPickerResult::Pending
    }

    fn move_browse_selection(&mut self, delta: isize) {
        if self.entries.is_empty() {
            return;
        }
        let len = self.entries.len() as isize;
        let current = self.browse_state.selected().unwrap_or(0) as isize;
        let next = if delta.abs() == 1 {
            (current + delta).rem_euclid(len) as usize
        } else {
            (current + delta).clamp(0, len - 1) as usize
        };
        self.browse_state.select(Some(next));
    }

    fn open_dir(&mut self, dir: PathBuf) {
        self.drive_select = false;
        self.cwd = dir;
        self.entries = list_dir_entries(&self.cwd);
        self.browse_state.select((!self.entries.is_empty()).then_some(0));
        self.search_buffer.clear();
        self.status_note = None;
    }

    fn go_parent(&mut self) {
        if self.drive_select {
            return;
        }
        if let Some(parent) = self.cwd.parent().map(Path::to_path_buf) {
            self.open_dir(parent);
        } else if cfg!(target_os = "windows") {
            self.drive_select = true;
            self.entries = windows_drives();
            self.browse_state.select((!self.entries.is_empty()).then_some(0));
            self.search_buffer.clear();
            self.status_note = None;
        }
    }

    fn scan_selected_or_cwd(&mut self) {
        let target = match self.browse_state.selected().and_then(|i| self.entries.get(i)) {
            Some(BrowseEntry::Dir { path, .. }) => path.clone(),
            _ if !self.drive_select => self.cwd.clone(),
            _ => return,
        };

        let found = scan_folder_for_scatter(&target, Self::MAX_SCAN_DEPTH);
        if found.is_empty() {
            self.status_note =
                Some(format!("No scatter .xml files found in {}.", target.display()));
        } else {
            self.detected = found;
            self.detected_idx = 0;
            self.sync_detected_state();
            self.mode = PickerMode::Detected;
            self.status_note = None;
        }
    }

    fn jump_to_matching(&mut self) {
        if self.search_buffer.is_empty() {
            return;
        }
        let search = self.search_buffer.to_lowercase();
        if let Some(index) = self.entries.iter().position(|entry| {
            entry.search_name().is_some_and(|name| name.to_lowercase().starts_with(&search))
        }) {
            self.browse_state.select(Some(index));
        }
    }

    pub fn render_panel(&mut self, inner: Rect, buf: &mut Buffer, theme: &Theme) {
        if inner.width < 24 || inner.height < 10 {
            return;
        }

        match self.mode {
            PickerMode::Detected => self.render_detected(inner, buf, theme),
            PickerMode::Browse => self.render_browse(inner, buf, theme),
        }
    }

    fn render_detected(&mut self, inner: Rect, buf: &mut Buffer, theme: &Theme) {
        let panel_width = inner.width.saturating_sub(4).min(68);
        let list_rows = (self.detected.len() as u16 * 2).max(2);
        let max_card_height = inner.height.saturating_sub(4).max(6);
        let card_height = (list_rows + 4).min(max_card_height);
        let total_height = (card_height + 4).min(inner.height);

        let container = inner.centered_fixed(panel_width, total_height);
        let [card_area, _, btn_area] = Layout::vertical([
            Constraint::Min(6),
            Constraint::Length(1),
            Constraint::Length(3),
        ])
        .areas(container);

        let card_title = format!(" Detected Scatter XML ({}) ", self.detected.len());
        let card_block = Block::default()
            .title(Line::from(Span::styled(card_title, theme.style_accent_bold())))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme.style_border(false))
            .padding(Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(theme.background));

        let list_area = card_block.inner(card_area);
        Clear.render(card_area, buf);
        card_block.render(card_area, buf);

        let loc_max = list_area.width.saturating_sub(14).max(16) as usize;
        let highlight_style =
            Style::default().bg(theme.accent).fg(theme.background).add_modifier(Modifier::BOLD);

        let items: Vec<ListItem<'_>> = self
            .detected
            .iter()
            .enumerate()
            .map(|(idx, candidate)| {
                let is_selected = self.detected_state.selected() == Some(idx);
                let name_style = if is_selected {
                    highlight_style
                } else {
                    Style::default().fg(theme.text).add_modifier(Modifier::BOLD)
                };
                let count_style = if is_selected {
                    highlight_style
                } else if candidate.found_count == candidate.image_count {
                    Style::default().fg(theme.success)
                } else {
                    Style::default().fg(theme.warning)
                };
                let loc_style = if is_selected { highlight_style } else { theme.style_muted() };
                let loc = short_location(&candidate.parent_dir, loc_max);

                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(format!("{}  —  ", candidate.name), name_style),
                        Span::styled(
                            format!("{}/{} images", candidate.found_count, candidate.image_count),
                            count_style,
                        ),
                    ]),
                    Line::from(Span::styled(format!("Location: {loc}"), loc_style)),
                ])
            })
            .collect();

        let list = List::new(items).highlight_symbol(">> ").highlight_style(highlight_style);
        StatefulWidgetRef::render_ref(&list, list_area, buf, &mut self.detected_state);

        let browse_focused = self.detected_idx >= self.detected.len();
        let browse_rect = btn_area.centered_fixed(34, 3);
        let browse_style =
            if browse_focused { theme.style_accent_bold() } else { theme.style_muted() };
        Clear.render(browse_rect, buf);
        Paragraph::new("[B] Browse Folders Manually")
            .alignment(Alignment::Center)
            .style(browse_style)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(theme.style_border(browse_focused))
                    .style(Style::default().bg(theme.background)),
            )
            .render(browse_rect, buf);
    }

    fn render_browse(&mut self, inner: Rect, buf: &mut Buffer, theme: &Theme) {
        let panel_width = inner.width.saturating_sub(4).min(68);
        let panel_height = inner.height.saturating_sub(2).max(9);
        let container = inner.centered_fixed(panel_width, panel_height);

        let [card_area, _, note_area] = Layout::vertical([
            Constraint::Min(6),
            Constraint::Length(1),
            Constraint::Length(2),
        ])
        .areas(container);

        let card_title = Span::styled(" Browse Folders & Scatter XML ", theme.style_accent_bold());
        let card_block = Block::default()
            .title(Line::from(card_title))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme.style_border(false))
            .padding(Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(theme.background));

        let card_inner = card_block.inner(card_area);
        Clear.render(card_area, buf);
        card_block.render(card_area, buf);

        let [path_row, divider_row, list_area] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .areas(card_inner);

        let path_max = card_inner.width.saturating_sub(9).max(16) as usize;
        let path_text = if self.drive_select {
            "Folder: Select Windows drive".to_string()
        } else {
            format!("Folder: {}", short_location(&self.cwd.to_string_lossy(), path_max))
        };
        Paragraph::new(path_text).style(theme.style_accent_bold()).render(path_row, buf);
        Paragraph::new("─".repeat(card_inner.width as usize))
            .style(theme.style_muted())
            .render(divider_row, buf);

        let selected = self.browse_state.selected();
        let highlight_style =
            Style::default().bg(theme.accent).fg(theme.background).add_modifier(Modifier::BOLD);

        let items: Vec<ListItem<'_>> = self
            .entries
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                let style = if selected == Some(idx) {
                    highlight_style
                } else {
                    match entry {
                        BrowseEntry::Parent | BrowseEntry::Dir { .. } => {
                            Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)
                        }
                        BrowseEntry::Xml { .. } => Style::default().fg(theme.text),
                    }
                };
                ListItem::new(Line::from(Span::styled(entry.label(), style)))
            })
            .collect();

        let list = List::new(items).highlight_symbol(">> ").highlight_style(highlight_style);
        StatefulWidgetRef::render_ref(&list, list_area, buf, &mut self.browse_state);

        let has_xml_or_sub = self.entries.iter().any(|e| !matches!(e, BrowseEntry::Parent));
        let top_note = if let Some(note) = &self.status_note {
            Span::styled(note.as_str(), Style::default().fg(theme.warning))
        } else if !has_xml_or_sub {
            Span::styled("No subfolders or .xml files in this folder.", theme.style_muted())
        } else {
            Span::styled("Showing folder names and .xml files only.", theme.style_muted())
        };
        let bottom_note = Span::styled(
            "Press [Space] on a folder to scan inside it for scatter XMLs.",
            theme.style_muted(),
        );
        Paragraph::new(vec![Line::from(top_note), Line::from(bottom_note)])
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true })
            .render(note_area, buf);
    }
}

fn initial_browse_dir() -> PathBuf {
    std::env::current_dir()
        .ok()
        .or_else(dirs::desktop_dir)
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn detect_default_scatter(cwd: &Path) -> Vec<ScatterCandidate> {
    let mut roots = vec![cwd.to_path_buf()];
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
        && exe_dir != cwd
    {
        roots.push(exe_dir.to_path_buf());
    }

    let mut seen = HashSet::new();
    let mut results = Vec::new();
    for root in &roots {
        collect_scatter_files(root, ScatterPicker::MAX_SCAN_DEPTH, &mut seen, &mut results);
    }
    if results.is_empty()
        && let Some(desktop) = dirs::desktop_dir()
        && !roots.contains(&desktop)
    {
        collect_scatter_files(&desktop, ScatterPicker::MAX_SCAN_DEPTH, &mut seen, &mut results);
    }
    sort_candidates(&mut results);
    results
}

fn scan_folder_for_scatter(root: &Path, max_depth: usize) -> Vec<ScatterCandidate> {
    let mut seen = HashSet::new();
    let mut results = Vec::new();
    collect_scatter_files(root, max_depth, &mut seen, &mut results);
    sort_candidates(&mut results);
    results
}

fn collect_scatter_files(
    start_dir: &Path,
    max_depth: usize,
    seen: &mut HashSet<PathBuf>,
    results: &mut Vec<ScatterCandidate>,
) {
    // Breadth-first traversal ensures depth 1/2 ROM folders are inspected
    // before deep subdirectories exhaust the directory budget.
    let mut queue = VecDeque::from([(start_dir.to_path_buf(), 0usize)]);
    let mut visited_dirs = 0usize;

    while let Some((dir, depth)) = queue.pop_front() {
        if visited_dirs >= ScatterPicker::MAX_SCAN_DIRS {
            break;
        }
        visited_dirs += 1;

        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if depth < max_depth && !should_skip_dir(&path) {
                    queue.push_back((path, depth + 1));
                }
                continue;
            }

            if !is_xml_file(&path) {
                continue;
            }

            let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !seen.insert(canonical) {
                continue;
            }

            if let Some(candidate) = scatter_candidate(&path) {
                results.push(candidate);
            }
        }
    }
}

fn scatter_candidate(path: &Path) -> Option<ScatterCandidate> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > ScatterPicker::MAX_SCATTER_BYTES {
        return None;
    }

    let items = load_scatter_review(path).ok()?;
    if items.is_empty() {
        return None;
    }

    let image_count = items.iter().filter(|item| item.downloadable).count();
    let found_count = items.iter().filter(|item| item.downloadable && item.found).count();
    let name = path.file_name()?.to_string_lossy().into_owned();
    let parent_dir = path
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .unwrap_or_default();

    Some(ScatterCandidate {
        path: path.to_path_buf(),
        name,
        parent_dir,
        found_count,
        image_count,
    })
}

fn sort_candidates(candidates: &mut [ScatterCandidate]) {
    candidates.sort_by(|a, b| {
        a.parent_dir
            .to_lowercase()
            .cmp(&b.parent_dir.to_lowercase())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

fn short_location(path: &str, max_chars: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= max_chars || max_chars < 8 {
        return path.to_string();
    }

    let tail_len = max_chars.saturating_sub(3);
    let tail_start = chars.len() - tail_len;
    let slice: String = chars[tail_start..].iter().collect();
    let trimmed = slice
        .find(['\\', '/'])
        .map(|idx| &slice[idx..])
        .unwrap_or(&slice);
    format!("...{trimmed}")
}

fn should_skip_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    name.starts_with('.')
        || name.eq_ignore_ascii_case("target")
        || name.eq_ignore_ascii_case("node_modules")
        || name.eq_ignore_ascii_case("appdata")
        || name.eq_ignore_ascii_case("windows")
        || name.eq_ignore_ascii_case("program files")
        || name.eq_ignore_ascii_case("program files (x86)")
}

fn is_xml_file(path: &Path) -> bool {
    path.is_file() && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
}

fn list_dir_entries(dir: &Path) -> Vec<BrowseEntry> {
    let mut dirs = Vec::new();
    let mut xmls = Vec::new();

    if let Ok(read_dir) = fs::read_dir(dir) {
        for entry in read_dir.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            if path.is_dir() {
                dirs.push(BrowseEntry::Dir { name, path });
            } else if is_xml_file(&path) {
                xmls.push(BrowseEntry::Xml { name, path });
            }
        }
    }

    dirs.sort_by_key(|entry| entry.label().to_lowercase());
    xmls.sort_by_key(|entry| entry.label().to_lowercase());

    let mut entries = Vec::with_capacity(1 + dirs.len() + xmls.len());
    if dir.parent().is_some() || cfg!(target_os = "windows") {
        entries.push(BrowseEntry::Parent);
    }
    entries.extend(dirs);
    entries.extend(xmls);
    entries
}

fn windows_drives() -> Vec<BrowseEntry> {
    #[cfg(target_os = "windows")]
    {
        (b'A'..=b'Z')
            .filter_map(|letter| {
                let name = format!("{}:\\", letter as char);
                let path = PathBuf::from(&name);
                path.exists().then_some(BrowseEntry::Dir { name, path })
            })
            .collect()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{BrowseEntry, list_dir_entries, scan_folder_for_scatter, short_location};

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let dir = std::env::temp_dir().join(format!("antumbra_scatter_{name}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn list_dir_entries_shows_only_folders_and_xml_files() {
        let root = temp_dir("filter");
        fs::create_dir_all(root.join("images")).unwrap();
        fs::write(root.join("official.xml"), "<root/>").unwrap();
        fs::write(root.join("flash.bat"), "@echo off").unwrap();
        fs::write(root.join("notes.txt"), "ignore").unwrap();

        let entries = list_dir_entries(&root);
        let labels: Vec<String> = entries.iter().map(BrowseEntry::label).collect();
        assert_eq!(labels, vec!["../", "images/", "official.xml"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_folder_detects_nested_same_named_scatter_xmls() {
        let root = temp_dir("scan");
        let rom_dir = root.join("cosportrom");
        let images_dir = rom_dir.join("images");
        fs::create_dir_all(&images_dir).unwrap();

        let scatter_body = concat!(
            "<scatter><partition_index name=\"0\">",
            "<partition_name>boot</partition_name>",
            "<file_name>boot.img</file_name>",
            "<is_download>true</is_download>",
            "</partition_index></scatter>",
        );
        fs::write(rom_dir.join("MT6895_scatter.xml"), scatter_body).unwrap();
        fs::write(images_dir.join("MT6895_scatter.xml"), scatter_body).unwrap();
        fs::write(rom_dir.join("config.xml"), "<config><value>1</value></config>").unwrap();

        let found = scan_folder_for_scatter(&root, 2);
        assert_eq!(found.len(), 2);
        assert!(found.iter().any(|item| item.parent_dir.ends_with("cosportrom")));
        assert!(found.iter().any(|item| item.parent_dir.ends_with("images")));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn short_location_keeps_trailing_folder_names() {
        let path = r"C:\Users\HAWK\Desktop\cosportrom\images";
        assert_eq!(short_location(path, 26), r"...\cosportrom\images");
    }
}
