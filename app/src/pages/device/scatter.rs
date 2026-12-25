/*
    SPDX-License-Identifier: AGPL-3.0-or-later
    SPDX-FileCopyrightText: 2026 Shomy
*/

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block,
    BorderType,
    Borders,
    List,
    ListItem,
    ListState,
    Paragraph,
    StatefulWidgetRef,
    Widget,
};

use super::actions::load_scatter_review;
use crate::components::footer::Footer;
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
    folder_label: String,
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
    detected_state: ListState,
    entries: Vec<BrowseEntry>,
    browse_state: ListState,
    search_buffer: String,
    last_input_time: Instant,
    status_note: Option<String>,
}

impl ScatterPicker {
    const ELAPSED_MAX: Duration = Duration::from_millis(500);
    const MAX_SCAN_DIRS: usize = 64;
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
            detected_state,
            entries,
            browse_state,
            search_buffer: String::new(),
            last_input_time: Instant::now(),
            status_note: None,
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
                let current = self.detected_state.selected().unwrap_or(0);
                let prev = if current == 0 { total - 1 } else { current - 1 };
                self.detected_state.select(Some(prev));
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let current = self.detected_state.selected().unwrap_or(0);
                let next = if current + 1 >= total { 0 } else { current + 1 };
                self.detected_state.select(Some(next));
            }
            KeyCode::PageUp => {
                let current = self.detected_state.selected().unwrap_or(0);
                self.detected_state.select(Some(current.saturating_sub(5)));
            }
            KeyCode::PageDown => {
                let current = self.detected_state.selected().unwrap_or(0);
                self.detected_state.select(Some((current + 5).min(total - 1)));
            }
            KeyCode::Char('b') | KeyCode::Char('B') | KeyCode::Tab => {
                self.mode = PickerMode::Browse;
                self.status_note = None;
            }
            KeyCode::Char('r') | KeyCode::Char('R') => {
                self.detected = detect_default_scatter(&self.cwd);
                if self.detected.is_empty() {
                    self.mode = PickerMode::Browse;
                    self.status_note = Some("No scatter .xml files found nearby.".into());
                } else {
                    self.detected_state.select(Some(0));
                    self.status_note = None;
                }
            }
            KeyCode::Enter => {
                let selected = self.detected_state.selected().unwrap_or(0);
                if let Some(candidate) = self.detected.get(selected) {
                    return ScatterPickerResult::Selected(candidate.path.clone());
                }
                self.mode = PickerMode::Browse;
                self.status_note = None;
            }
            _ => {}
        }

        ScatterPickerResult::Pending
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

        let found = scan_folder_for_scatter(&target, 2);
        if found.is_empty() {
            self.status_note =
                Some(format!("No scatter .xml files found in {}.", target.display()));
        } else {
            self.detected = found;
            self.detected_state.select(Some(0));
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

    pub fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent))
            .style(Style::default().bg(theme.background))
            .title(" Select scatter file ");

        let inner = block.inner(area);
        block.render(area, buf);

        let [header_area, list_area, footer_area] =
            Layout::vertical([Constraint::Length(2), Constraint::Min(0), Constraint::Length(1)])
                .areas(inner);

        match self.mode {
            PickerMode::Detected => {
                self.render_detected(header_area, list_area, footer_area, buf, theme);
            }
            PickerMode::Browse => {
                self.render_browse(header_area, list_area, footer_area, buf, theme);
            }
        }
    }

    fn render_detected(
        &mut self,
        header_area: Rect,
        list_area: Rect,
        footer_area: Rect,
        buf: &mut Buffer,
        theme: &Theme,
    ) {
        let [title_row, note_row] =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(header_area);

        let heading = format!(" Detected {} scatter XML file(s)", self.detected.len());
        Paragraph::new(heading)
            .style(Style::default().fg(theme.accent).add_modifier(Modifier::BOLD))
            .render(title_row, buf);

        let sub = self
            .status_note
            .as_deref()
            .unwrap_or(" Choose a scatter XML or browse another folder");
        Paragraph::new(sub).style(theme.style_muted()).render(note_row, buf);

        let selected = self.detected_state.selected();
        let highlight_style =
            Style::default().bg(theme.accent).fg(theme.background).add_modifier(Modifier::BOLD);

        let mut items: Vec<ListItem<'_>> = self
            .detected
            .iter()
            .enumerate()
            .map(|(idx, candidate)| {
                let is_selected = selected == Some(idx);
                let meta = if candidate.folder_label.is_empty() {
                    format!("{} images", candidate.image_count)
                } else {
                    format!("{} • {} images", candidate.folder_label, candidate.image_count)
                };
                let name_style = if is_selected {
                    highlight_style
                } else {
                    Style::default().fg(theme.text).add_modifier(Modifier::BOLD)
                };
                let meta_style = if is_selected { highlight_style } else { theme.style_muted() };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{}  ", candidate.name), name_style),
                    Span::styled(format!("({meta})"), meta_style),
                ]))
            })
            .collect();

        let browse_selected = selected == Some(self.detected.len());
        let browse_style = if browse_selected {
            highlight_style
        } else {
            Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)
        };
        items.push(ListItem::new(Line::from(Span::styled("Browse folders...", browse_style))));

        let list = List::new(items).highlight_symbol(">> ").highlight_style(highlight_style);
        StatefulWidgetRef::render_ref(&list, list_area, buf, &mut self.detected_state);

        Footer::new("[↑/↓] Navigate • [Enter] Select • [B] Browse • [R] Rescan • [Esc] Cancel")
            .render(footer_area, buf, theme);
    }

    fn render_browse(
        &mut self,
        header_area: Rect,
        list_area: Rect,
        footer_area: Rect,
        buf: &mut Buffer,
        theme: &Theme,
    ) {
        let [title_row, note_row] =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(header_area);

        let path_title = if self.drive_select {
            " Select drive".to_string()
        } else {
            format!(" 📂 {}", self.cwd.display())
        };
        Paragraph::new(path_title)
            .style(Style::default().fg(theme.accent).add_modifier(Modifier::BOLD))
            .render(title_row, buf);

        let has_xml_or_sub = self.entries.iter().any(|e| !matches!(e, BrowseEntry::Parent));
        let sub = if let Some(note) = &self.status_note {
            (note.as_str(), Style::default().fg(theme.warning))
        } else if !has_xml_or_sub {
            (" No subfolders or .xml files in this folder", theme.style_muted())
        } else {
            (" Showing folders and .xml files only", theme.style_muted())
        };
        Paragraph::new(sub.0).style(sub.1).render(note_row, buf);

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

        let list = List::new(items).highlight_style(highlight_style);
        StatefulWidgetRef::render_ref(&list, list_area, buf, &mut self.browse_state);

        let hints = if self.detected.is_empty() {
            "[↑/↓] Nav • [Enter] Open • [Space] Scan XMLs • [Backspace] Up • [Esc] Cancel"
        } else {
            "[↑/↓] Nav • [Enter] Open • [Space] Scan XMLs • [Tab] Detected • [Esc] Cancel"
        };
        Footer::new(hints).render(footer_area, buf, theme);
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
        collect_scatter_files(root, root, 1, &mut seen, &mut results);
    }
    if results.is_empty()
        && let Some(desktop) = dirs::desktop_dir()
        && !roots.contains(&desktop)
    {
        collect_scatter_files(&desktop, &desktop, 1, &mut seen, &mut results);
    }
    sort_candidates(&mut results);
    results
}

fn scan_folder_for_scatter(root: &Path, max_depth: usize) -> Vec<ScatterCandidate> {
    let mut seen = HashSet::new();
    let mut results = Vec::new();
    collect_scatter_files(root, root, max_depth, &mut seen, &mut results);
    sort_candidates(&mut results);
    results
}

fn collect_scatter_files(
    base_root: &Path,
    start_dir: &Path,
    max_depth: usize,
    seen: &mut HashSet<PathBuf>,
    results: &mut Vec<ScatterCandidate>,
) {
    let mut stack = vec![(start_dir.to_path_buf(), 0usize)];
    let mut visited_dirs = 0usize;

    while let Some((dir, depth)) = stack.pop() {
        if visited_dirs >= ScatterPicker::MAX_SCAN_DIRS {
            break;
        }
        visited_dirs += 1;

        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if depth < max_depth && !should_skip_dir(&path) {
                    stack.push((path, depth + 1));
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

            if let Some(candidate) = scatter_candidate(base_root, &path) {
                results.push(candidate);
            }
        }
    }
}

fn scatter_candidate(base_root: &Path, path: &Path) -> Option<ScatterCandidate> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > ScatterPicker::MAX_SCATTER_BYTES {
        return None;
    }

    let items = load_scatter_review(path).ok()?;
    if items.is_empty() {
        return None;
    }

    let image_count = items.iter().filter(|item| item.downloadable).count();
    let name = path.file_name()?.to_string_lossy().into_owned();
    let folder_label = path
        .parent()
        .and_then(|parent| parent.strip_prefix(base_root).ok())
        .map(|rel| rel.to_string_lossy().into_owned())
        .unwrap_or_default();

    Some(ScatterCandidate { path: path.to_path_buf(), name, folder_label, image_count })
}

fn sort_candidates(candidates: &mut [ScatterCandidate]) {
    candidates.sort_by(|a, b| {
        a.folder_label
            .is_empty()
            .cmp(&b.folder_label.is_empty())
            .reverse()
            .then_with(|| a.folder_label.to_lowercase().cmp(&b.folder_label.to_lowercase()))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

fn should_skip_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    name.starts_with('.')
        || name.eq_ignore_ascii_case("target")
        || name.eq_ignore_ascii_case("node_modules")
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

    use super::{BrowseEntry, list_dir_entries, scan_folder_for_scatter};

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
    fn scan_folder_detects_multiple_scatter_xmls_and_ignores_other_xml() {
        let root = temp_dir("scan");
        let scatter_body = concat!(
            "<scatter><partition_index name=\"0\">",
            "<partition_name>boot</partition_name>",
            "<file_name>boot.img</file_name>",
            "<is_download>true</is_download>",
            "</partition_index></scatter>",
        );
        fs::write(root.join("official_deeptest.xml"), scatter_body).unwrap();
        fs::write(root.join("unofficial_unlock.xml"), scatter_body).unwrap();
        fs::write(root.join("config.xml"), "<config><value>1</value></config>").unwrap();

        let found = scan_folder_for_scatter(&root, 1);
        let names: Vec<&str> = found.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, vec!["official_deeptest.xml", "unofficial_unlock.xml"]);

        let _ = fs::remove_dir_all(&root);
    }
}
