/*
    SPDX-License-Identifier: AGPL-3.0-or-later
    SPDX-FileCopyrightText: 2026 Shomy
*/
// 5L0P-F1NG3RPR1NT: GPT-6-20261009

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};

use human_bytes::human_bytes;
use penumbra::activity::Activity;
use penumbra::hacc::BootPartition;
use penumbra::port::ConnectionType;
use penumbra::{DevInfoData, Partition};
use ratatui::Frame;
#[cfg(target_os = "windows")]
use ratatui::crossterm::event::KeyEventKind;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block,
    BorderType,
    Borders,
    Clear,
    Padding,
    Paragraph,
    Row,
    Table,
    Widget,
    Wrap,
};
use unicode_width::UnicodeWidthStr;

use super::actions::{actions, load_scatter_review};
use super::scatter::{ScatterPicker, ScatterPickerResult};
use super::worker::{ConnectParams, DeviceCommand, DeviceEvent, DeviceStatus, ScatterReviewItem};
use crate::app::{AppCtx, AppPage};
use crate::components::footer::Footer;
use crate::components::selectable_list::{
    ListItemEntry,
    ListItemEntryBuilder,
    SelectableList,
    SelectableListBuilder,
};
use crate::components::{
    ActivityExt,
    ActivityIndicator,
    Badge,
    Component,
    ExplorerResult,
    FileExplorer,
    ProgressBar,
    RectExt,
    Stars,
};
use crate::helpers::SoCExt;
use crate::pages::{DA_MODE_INSTRUCTIONS, Page};
use crate::pages::device::worker;

/// Which panel currently receives key input.
enum FocusedPanel {
    Menu,
    PartitionMenu,
}

pub struct DevicePage {
    cmd_tx: Option<Sender<DeviceCommand>>,
    event_rx: Option<Receiver<DeviceEvent>>,

    status: DeviceStatus,
    activity: Activity,
    header_status: Option<String>,
    devinfo: Option<DevInfoData>,

    stars: Stars,
    progress_bar: ProgressBar,
    menu: SelectableList,
    partition_list: SelectableList,
    saved_partition_items: Option<Vec<ListItemEntry>>,
    explorer: Option<FileExplorer>,
    scatter_picker: Option<ScatterPicker>,
    current_time: String,

    focused: FocusedPanel,

    /// Cleared when a respawn cannot possibly succeed, so `update` stops retrying.
    reconnect: bool,
    busy: bool,
    explorer_dirs_only: bool,
    scatter_review_mode: bool,
    scatter_items: Vec<ScatterReviewItem>,
    scatter_path: Option<PathBuf>,
    pending_scatter: Option<(PathBuf, Vec<String>)>,
    slot_mode: bool,
    active_slot: Option<String>,
    slot_target: Option<BootPartition>,
}

impl DevicePage {
    const HIGHLIGHT_SYMBOL: &'static str = ">> ";
    const TIME_FORMAT: &'static str = "%Y-%m-%d %H:%M:%S";

    fn now() -> String {
        chrono::Local::now().format(Self::TIME_FORMAT).to_string()
    }

    pub fn new() -> Self {
        let action_labels = actions();
        let menu_items = action_labels
            .iter()
            .map(|a| ListItemEntryBuilder::default().label(a.label().into()).build().unwrap())
            .chain(["Change Active Slot", "Back to Menu"].into_iter().map(|label| {
                ListItemEntryBuilder::default().label(label.into()).build().unwrap()
            }))
            .collect();

        let menu = SelectableListBuilder::default()
            .items(menu_items)
            .highlight_symbol(Self::HIGHLIGHT_SYMBOL)
            .build()
            .unwrap();

        let partition_list = SelectableListBuilder::default()
            .items(Vec::new())
            .highlight_symbol(Self::HIGHLIGHT_SYMBOL)
            .highlight_on_onfocus(false)
            .build()
            .unwrap();

        Self {
            cmd_tx: None,
            event_rx: None,
            status: DeviceStatus::Disconnected,
            activity: Activity::Idle,
            header_status: None,
            devinfo: None,
            stars: Stars::default(),
            progress_bar: ProgressBar::new(),
            current_time: Self::now(),
            menu,
            partition_list,
            saved_partition_items: None,
            explorer: None,
            scatter_picker: None,
            focused: FocusedPanel::Menu,
            reconnect: true,
            busy: false,
            explorer_dirs_only: false,
            scatter_review_mode: false,
            scatter_items: Vec::new(),
            scatter_path: None,
            pending_scatter: None,
            slot_mode: false,
            active_slot: None,
            slot_target: None,
        }
    }

    fn connect(&mut self, ctx: &AppCtx) {
        if self.cmd_tx.is_some() {
            return;
        }

        let read = |p: &Option<PathBuf>| p.as_ref().and_then(|p| std::fs::read(p).ok());

        // TODO: Allow to specify VID/PID from config or CLI args
        let params = ConnectParams {
            vid: None,
            pid: None,
            da_data: read(&ctx.da_path).or_else(|| Some(crate::bundled::GT_NEO_3_DA.to_vec())),
            preloader_data: read(&ctx.preloader_path),
            auth_data: read(&ctx.auth_file_path).or_else(|| Some(crate::bundled::GT_NEO_3_AUTH.to_vec())),
        };

        let (cmd_tx, event_rx) = worker::spawn(params);
        self.cmd_tx = Some(cmd_tx);
        self.event_rx = Some(event_rx);
    }

    fn partition_items(partitions: &[Partition]) -> Vec<ListItemEntry> {
        partitions
            .iter()
            .map(|p| {
                ListItemEntry::new(
                    format!("{} ({})", p.name, human_bytes(p.size as f64)),
                    Some(p.name.clone()),
                    None,
                )
            })
            .collect()
    }

    fn send(&self, cmd: DeviceCommand) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }

    fn reset(&mut self) {
        self.cmd_tx = None;
        self.event_rx = None;
        self.status = DeviceStatus::Disconnected;
        self.activity = Activity::Idle;
        self.progress_bar.reset();
        self.explorer = None;
        self.scatter_picker = None;
        self.focused = FocusedPanel::Menu;
        self.busy = false;
        self.header_status = None;
    }

    fn process_events(&mut self, ctx: &mut AppCtx) {
        let Some(rx) = &self.event_rx else { return };

        while let Ok(event) = rx.try_recv() {
            match event {
                DeviceEvent::StatusChanged(status) => {
                    if matches!(status, DeviceStatus::Disconnected) {
                        self.progress_bar.reset();
                        self.busy = false;
                        self.active_slot = None;
                    }
                    self.status = status;
                }

                DeviceEvent::Connected { devinfo, partitions } => {
                    self.devinfo = Some(devinfo);
                    self.partition_list.items = Self::partition_items(&partitions);
                    if let Some((scatter, selected_names)) = self.pending_scatter.take() {
                        self.header_status = Some("Device connected; starting scatter flash...".into());
                        self.busy = true;
                        self.send(DeviceCommand::FlashPreparedScatter { scatter, selected_names });
                    }
                }

                DeviceEvent::ActiveSlotChanged(result) => {
                    match result {
                        Ok(slot) => { self.active_slot = Some(slot); self.header_status = None; }
                        Err(error) => { self.active_slot = None; self.header_status = Some(error); }
                    }
                }

                DeviceEvent::PartitionsChanged(partitions) => {
                    self.partition_list.items = Self::partition_items(&partitions);
                    let steps = self.partition_list.selected_index().unwrap_or(0).abs_diff(0);
                    self.partition_list.previous_by(steps);
                }

                DeviceEvent::NeedPartitions => {
                    self.busy = false;
                    self.focused = FocusedPanel::PartitionMenu;
                    self.partition_list.toggled = true;
                    self.partition_list.clear_toggles();
                }

                DeviceEvent::NeedScatterFiles(items) => {
                    self.saved_partition_items = Some(self.partition_list.items.clone());
                    self.busy = false;
                    self.focused = FocusedPanel::PartitionMenu;
                    self.partition_list.toggled = true;
                    self.partition_list.clear_toggles();
                    let name_width = items.iter().map(|item| item.name.len()).max().unwrap_or(9).max(9);
                    let image_width = items.iter().map(|item| item.filename.len()).max().unwrap_or(5).max(5);
                    self.partition_list.items = items
                        .iter()
                        .map(|item| {
                            let (status, marker) = if !item.downloadable {
                                ("NOT FLASHABLE", "—")
                            } else if item.found {
                                ("FOUND", "✓")
                            } else {
                                ("MISSING", "✗")
                            };
                            ListItemEntry::new(
                                format!("{:<name_width$}  {:<image_width$}  {} {}", item.name, item.filename, marker, status),
                                Some(item.name.clone()),
                                None,
                            )
                        })
                        .collect();

                    // Found, flashable images are selected by default. Space toggles
                    // individual entries, matching Penumbra's existing partition picker.
                    for (index, item) in items.iter().enumerate() {
                        if item.downloadable && item.found {
                            self.partition_list.state.select(Some(index));
                            self.partition_list.toggle_selected();
                        }
                    }
                    self.partition_list.state.select(Some(0));
                    if !self.slot_mode {
                        self.header_status = None;
                    }
                }

                DeviceEvent::NeedFile { title, directories_only, extensions } => {
                    self.explorer_dirs_only = directories_only;
                    let explorer = FileExplorer::new(title).map(|explorer| {
                        if directories_only { explorer.directories_only() } else { explorer }
                    });

                    let explorer = explorer.map(|explorer| {
                        if let Some(extensions) = extensions {
                            explorer.extensions(&extensions)
                        } else {
                            explorer
                        }
                    });

                    match explorer {
                        Ok(explorer) => self.explorer = Some(explorer),
                        Err(e) => {
                            error_dialog!(ctx, format!("Failed to open file browser: {e}"));
                            self.send(DeviceCommand::Cancel);
                        }
                    }
                }

                DeviceEvent::ProgressStart { total_bytes, message } => {
                    self.busy = true;
                    self.progress_bar.start(total_bytes, message);
                }
                DeviceEvent::ProgressUpdate { written, total, message } => {
                    // Some operations are dynamically sized (scatter) because
                    // of how protocol works in this regards.
                    if let Some(total) = total {
                        self.progress_bar.set_total(total);
                    }

                    self.progress_bar.set_written(written);
                    if let Some(msg) = message {
                        self.progress_bar.set_message(msg);
                    }
                }
                DeviceEvent::ProgressFinish { message } => {
                    self.progress_bar.finish(message);
                }

                DeviceEvent::HeaderStatus(msg) => self.header_status = Some(msg),

                DeviceEvent::ActivityChanged(activity) => {
                    if let Some(detail) = activity.detail() {
                        self.progress_bar.set_message(detail);
                    }
                    self.activity = activity;
                }

                DeviceEvent::ActionFinished => {
                    self.scatter_review_mode = false;
                    self.scatter_items.clear();
                    self.scatter_path = None;
                    if self.progress_bar.is_active() {
                        self.progress_bar.reset();
                    }

                    self.activity = Activity::Idle;
                    self.busy = false;
                    self.focused = FocusedPanel::Menu;
                    self.partition_list.toggled = false;
                    if let Some(items) = self.saved_partition_items.take() {
                        self.partition_list.items = items;
                    }
                    if !self.slot_mode {
                        self.header_status = None;
                    }
                }

                DeviceEvent::Fatal(msg) => {
                    // Hi, who did this to you :(
                    self.reconnect = false;
                    self.progress_bar.reset();
                    self.activity = Activity::Idle;
                    self.busy = false;

                    error_dialog!(ctx, msg);
                    ctx.change_page(AppPage::Welcome);
                }

                DeviceEvent::Error(msg) => {
                    self.progress_bar.reset();
                    self.activity = Activity::Idle;
                    self.busy = false;
                    error_dialog!(ctx, msg);
                }
            }
        }

        if matches!(rx.try_recv(), Err(TryRecvError::Disconnected)) {
            self.reset();
        }
    }

    fn handle_menu_input(&mut self, ctx: &mut AppCtx, key: KeyEvent) {
        if let Some(picker) = &mut self.scatter_picker {
            picker.render_panel(inner, frame.buffer_mut(), &ctx.theme);
            return;
        }

        if self.slot_mode {
            match key.code {
                KeyCode::Esc => {
                    self.slot_mode = false;
                    self.slot_target = None;
                    self.header_status = None;
                }
                KeyCode::Char('a') | KeyCode::Char('A') | KeyCode::Left => {
                    self.slot_target = Some(BootPartition::A);
                }
                KeyCode::Char('b') | KeyCode::Char('B') | KeyCode::Right => {
                    self.slot_target = Some(BootPartition::B);
                }
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    if !matches!(self.status, DeviceStatus::Connected(_)) {
                        error_dialog!(ctx, "Device not connected");
                        return;
                    }
                    self.busy = true;
                    self.header_status = Some("Reading active boot slot...".into());
                    self.send(DeviceCommand::RefreshActiveSlot);
                }
                KeyCode::Enter => {
                    if !matches!(self.status, DeviceStatus::Connected(_)) {
                        error_dialog!(ctx, "Device not connected");
                        return;
                    }
                    let Some(slot) = self.slot_target.clone() else {
                        self.header_status = Some("Select slot A or B first.".into());
                        return;
                    };
                    if self.active_slot.as_deref() == Some(slot_label(&slot)) {
                        self.header_status = Some("That slot is already active.".into());
                        return;
                    }
                    self.busy = true;
                    self.header_status = Some("Writing boot-control metadata...".into());
                    self.send(DeviceCommand::SetActiveSlot(slot));
                }
                _ => {}
            }
            return;
        }

        match key.code {
            KeyCode::Up | KeyCode::PageUp => self.menu.previous(),
            KeyCode::Down | KeyCode::PageDown => self.menu.next(),
            KeyCode::Enter => {
                let Some(idx) = self.menu.selected_index() else { return };
                let total_actions = actions().len();

                if idx == total_actions {
                    self.slot_mode = true;
                    self.slot_target = None;
                    if matches!(self.status, DeviceStatus::Connected(_)) {
                        self.busy = true;
                        self.header_status = Some("Reading active boot slot...".into());
                        self.send(DeviceCommand::RefreshActiveSlot);
                    } else {
                        self.active_slot = None;
                        self.header_status = None;
                    }
                    return;
                }
                if idx == total_actions + 1 {
                    ctx.change_page(AppPage::Welcome);
                    return;
                }

                // Scatter image review is the only local action; find it by
                // label so adding actions after it cannot route them to the picker.
                if actions().get(idx).is_some_and(|action| action.label() == "Flash from scatter file") {
                    self.open_scatter_picker();
                    return;
                }

                if !matches!(self.status, DeviceStatus::Connected(_)) {
                    error_dialog!(ctx, "Device not connected");
                    return;
                }

                self.busy = true;
                self.send(DeviceCommand::RunAction(idx));
            }
            _ => {}
        }
    }

    fn open_scatter_picker(&mut self) {
        self.scatter_picker = Some(ScatterPicker::open());
    }

    fn begin_scatter_review(&mut self, ctx: &mut AppCtx, path: PathBuf) {
        match load_scatter_review(&path) {
            Ok(items) if !items.is_empty() => {
                self.saved_partition_items = Some(self.partition_list.items.clone());
                self.scatter_path = Some(path);
                self.scatter_items = items.clone();
                self.scatter_review_mode = true;
                self.focused = FocusedPanel::PartitionMenu;
                self.partition_list.toggled = true;
                self.partition_list.clear_toggles();
                let name_width = items.iter().map(|item| item.name.len()).max().unwrap_or(9).max(9);
                let image_width = items.iter().map(|item| item.filename.len()).max().unwrap_or(5).max(5);
                self.partition_list.items = items.iter().map(|item| {
                    let (status, marker) = if !item.downloadable {
                        ("NOT FLASHABLE", "—")
                    } else if item.found {
                        ("FOUND", "✓")
                    } else {
                        ("MISSING", "✗")
                    };
                    ListItemEntry::new(
                        format!("{:<name_width$}  {:<image_width$}  {} {}", item.name, item.filename, marker, status),
                        Some(item.name.clone()), None)
                }).collect();
                for (index, item) in items.iter().enumerate() {
                    if item.downloadable && item.found {
                        self.partition_list.state.select(Some(index));
                        self.partition_list.toggle_selected();
                    }
                }
                self.partition_list.state.select(Some(0));
                self.header_status = None;
            }
            Ok(_) => { error_dialog!(ctx, "No partitions were found in the selected scatter file."); }
            Err(e) => { error_dialog!(ctx, format!("Unable to read scatter file: {e}")); }
        }
    }

    fn handle_partition_input(&mut self, ctx: &mut AppCtx, key: KeyEvent) {
        if self.scatter_review_mode {
            // Handle Escape/Enter before the generic list handler, which consumes
            // recognized keys and would otherwise swallow cancellation.
            match key.code {
                // A selects every available image; D clears all selections.
                // Only found, downloadable entries can be selected for flashing.
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    self.partition_list.clear_toggles();
                    for (index, item) in self.scatter_items.iter().enumerate() {
                        if item.downloadable && item.found {
                            self.partition_list.state.select(Some(index));
                            self.partition_list.toggle_selected();
                        }
                    }
                }
                KeyCode::Char('d') | KeyCode::Char('D') => {
                    self.partition_list.clear_toggles();
                    self.partition_list.state.select(Some(0));
                }
                KeyCode::Esc => {
                    self.scatter_review_mode = false;
                    self.scatter_items.clear();
                    self.scatter_path = None;
                    self.partition_list.toggled = false;
                    self.partition_list.clear_toggles();
                    if let Some(items) = self.saved_partition_items.take() {
                        self.partition_list.items = items;
                    }
                    self.focused = FocusedPanel::Menu;
                    if !self.slot_mode {
                        self.header_status = None;
                    }
                }
                KeyCode::Enter => {
                    let selected_names: Vec<String> = self.partition_list.checked_items()
                        .into_iter().filter_map(|item| item.value.clone()).collect();
                    if selected_names.is_empty() { return; }
                    let Some(scatter) = self.scatter_path.take() else { return };
                    self.scatter_review_mode = false;
                    self.partition_list.toggled = false;
                    self.partition_list.clear_toggles();
                    if let Some(items) = self.saved_partition_items.take() {
                        self.partition_list.items = items;
                    }
                    if matches!(self.status, DeviceStatus::Connected(_)) {
                        self.busy = true;
                        self.send(DeviceCommand::FlashPreparedScatter { scatter, selected_names });
                    } else {
                        self.pending_scatter = Some((scatter, selected_names));
                        self.busy = true;
                        self.header_status = Some("Waiting for device connection to flash selected images...".into());
                        self.connect(ctx);
                    }
                }
                _ => {
                    if self.partition_list.handle_key(key, ctx) {
                        return;
                    }
                }
            }
            return;
        }

        if self.partition_list.handle_key(key, ctx) {
            return;
        }

        match key.code {
            KeyCode::PageUp => self.partition_list.previous_by(5),
            KeyCode::PageDown => self.partition_list.next_by(5),
            KeyCode::Char('x') => self.partition_list.toggle_selected(),
            KeyCode::Esc => {
                self.partition_list.toggled = false;
                self.partition_list.clear_toggles();
                self.focused = FocusedPanel::Menu;
                self.send(DeviceCommand::Cancel);
            }
            KeyCode::Enter => {
                // The worker holds the real partitions data,
                // we only need to tell it which names were selected.
                let names: Vec<String> = self
                    .partition_list
                    .checked_items()
                    .into_iter()
                    .filter_map(|item| item.value.clone())
                    .collect();

                if names.is_empty() {
                    return;
                }

                self.send(DeviceCommand::PartitionsChosen(names));
            }
            _ => {}
        }
    }

    fn render_header(&self, frame: &mut Frame<'_>, area: Rect, ctx: &AppCtx) {
        let (status_str, status_style) = match self.status {
            DeviceStatus::Disconnected => (" Disconnected ", Style::default().fg(ctx.theme.muted)),
            DeviceStatus::Connecting => (" Connecting ", Style::default().fg(ctx.theme.warning)),
            DeviceStatus::Connected(conn_type) => {
                let status_str = match conn_type {
                    ConnectionType::Brom => " Connected (BROM) ",
                    ConnectionType::Preloader => " Connected (Preloader) ",
                    ConnectionType::Da => " Connected (DA) ",
                };
                (status_str, Style::default().fg(ctx.theme.success))
            }
        };

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::default().fg(ctx.theme.accent));

        let inner_area = block.inner(area);
        frame.render_widget(block, area);

        let left_len = (" Antumbra  | ".len() + status_str.len()) as u16;

        let [left_area, msg_area, _] = Layout::horizontal([
            Constraint::Length(left_len),
            Constraint::Min(0),
            Constraint::Length(2),
        ])
        .areas(inner_area);

        let left_header = Paragraph::new(Line::from(vec![
            Span::styled(" Antumbra ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(" | "),
            Span::styled(status_str, status_style),
        ]));

        frame.render_widget(left_header, left_area);

        if let Some(msg) = &self.header_status {
            let available_width = msg_area.width as usize;
            if available_width == 0 {
                return;
            }

            let style = Style::default().fg(ctx.theme.info);

            let msg_header = match msg.char_indices().nth(available_width) {
                Some(_) => {
                    if available_width > 1 {
                        let cutoff = msg
                            .char_indices()
                            .nth(available_width - 1)
                            .map_or(msg.len(), |(idx, _)| idx);

                        Paragraph::new(Line::from(vec![
                            Span::styled(&msg[..cutoff], style),
                            Span::styled("…", style),
                        ]))
                    } else {
                        let cutoff = msg
                            .char_indices()
                            .nth(available_width)
                            .map_or(msg.len(), |(idx, _)| idx);

                        Paragraph::new(Line::from(Span::styled(&msg[..cutoff], style)))
                    }
                }
                None => Paragraph::new(Line::from(Span::styled(msg.as_str(), style))),
            };

            frame.render_widget(msg_header.alignment(Alignment::Right), msg_area);
        }
    }

    fn render_content(&mut self, frame: &mut Frame<'_>, area: Rect, ctx: &AppCtx) {
        let [menu_area, _, info_area] = Layout::horizontal([
            Constraint::Percentage(30),
            Constraint::Length(2),
            Constraint::Percentage(70),
        ])
        .areas(area);

        match self.focused {
            FocusedPanel::Menu => {
                self.menu.set_focus(true);
                self.partition_list.set_focus(false);
            }
            FocusedPanel::PartitionMenu => {
                self.menu.set_focus(false);
                self.partition_list.set_focus(true);
            }
        }

        let menu_focused =
            self.menu.is_focused() && !self.slot_mode && self.scatter_picker.is_none();
        let menu_block = Block::default()
            .title(" Actions ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(ctx.theme.style_border(menu_focused));
        frame.render_widget(menu_block.clone(), menu_area);
        self.menu.render(menu_block.inner(menu_area), frame.buffer_mut(), &ctx.theme);

        let info_title = if self.scatter_review_mode {
            " Scatter Image Review "
        } else if self.slot_mode {
            " Active Boot Slot "
        } else if self.scatter_picker.is_some() {
            " Select Scatter File "
        } else {
            " Device Info "
        };
        let info_focused =
            self.partition_list.is_focused() || self.slot_mode || self.scatter_picker.is_some();
        let info_block = Block::default()
            .title(info_title)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(ctx.theme.style_border(info_focused));
        frame.render_widget(info_block.clone(), info_area);
        let inner = info_block.inner(info_area);

        // Scatter preflight is local-only: show the selected scatter's image list even
        // while the device is disconnected instead of the normal connection placeholder.
        if self.scatter_review_mode {
            // Keep the shortcut legend inside the review panel so users discover
            // bulk selection without having to know the key bindings in advance.
            let [list_area, help_area] =
                Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
            self.partition_list.render(list_area, frame.buffer_mut(), &ctx.theme);
            let help = Paragraph::new(Line::from(vec![
                Span::styled("[A]", Style::default().fg(ctx.theme.accent).add_modifier(Modifier::BOLD)),
                Span::raw(" Select all  "),
                Span::styled("[D]", Style::default().fg(ctx.theme.accent).add_modifier(Modifier::BOLD)),
                Span::raw(" Deselect all  "),
                Span::styled("[Space]", Style::default().fg(ctx.theme.accent).add_modifier(Modifier::BOLD)),
                Span::raw(" Toggle  "),
                Span::styled("[Enter]", Style::default().fg(ctx.theme.accent).add_modifier(Modifier::BOLD)),
                Span::raw(" Flash  "),
                Span::styled("[Esc]", Style::default().fg(ctx.theme.accent).add_modifier(Modifier::BOLD)),
                Span::raw(" Cancel"),
            ]))
            .style(Style::default().fg(ctx.theme.muted))
            .alignment(Alignment::Center);
            frame.render_widget(help, help_area);
            return;
        }

        if let Some(picker) = &mut self.scatter_picker {
            picker.render_panel(inner, frame.buffer_mut(), &ctx.theme);
            return;
        }

        if self.slot_mode {
            self.render_slot_mode(frame, inner, ctx);
            return;
        }

        if !matches!(self.status, DeviceStatus::Connected(_)) {
            let max_line = DA_MODE_INSTRUCTIONS
                .lines()
                .map(UnicodeWidthStr::width)
                .max()
                .unwrap_or(0) as u16;
            let box_width = (max_line + 4).min(inner.width);
            let inner_box_width = box_width.saturating_sub(4).max(1) as usize;
            let instruction_rows: u16 = DA_MODE_INSTRUCTIONS
                .lines()
                .map(|line| UnicodeWidthStr::width(line).max(1).div_ceil(inner_box_width) as u16)
                .sum();
            let box_height = instruction_rows + 2;
            let container = inner.centered_fixed(inner.width, 2 + box_height);

            let [status_area, _, box_area] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(0),
            ])
            .areas(container);

            frame.render_widget(
                Paragraph::new(Span::styled(
                    "Waiting for device connection…",
                    Style::default().fg(ctx.theme.warning).add_modifier(Modifier::BOLD),
                ))
                .alignment(Alignment::Center),
                status_area,
            );

            let msg_box_area = box_area.centered_fixed(box_width, box_height);
            let lines: Vec<Line<'_>> = DA_MODE_INSTRUCTIONS
                .lines()
                .map(|line| Line::from(Span::styled(line, ctx.theme.style_info())))
                .collect();
            frame.render_widget(Clear, msg_box_area);
            frame.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: true }).block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded)
                        .border_style(ctx.theme.style_border(false))
                        .padding(Padding::horizontal(1))
                        .style(Style::default().bg(ctx.theme.background)),
                ),
                msg_box_area,
            );
            return;
        }

        let [table_area, _, list_area] =
            Layout::vertical([Constraint::Length(8), Constraint::Length(1), Constraint::Min(0)])
                .areas(inner);

        if let Some(devinfo) = &self.devinfo {
            let hw_code = format!("0x{:X}", devinfo.hw_code);
            let sbc = if devinfo.target_config & 0x1 != 0 { "Yes" } else { "No" };
            let sla = if devinfo.target_config & 0x2 != 0 { "Yes" } else { "No" };
            let daa = if devinfo.target_config & 0x4 != 0 { "Yes" } else { "No" };

            let chip_name =
                devinfo.chip.map_or_else(|| "Unknown".into(), |c| c.marketing_seg_name());
            let socid = hex::encode(devinfo.soc_id);
            let meid = hex::encode(devinfo.meid);
            let rows = vec![
                Row::new(vec!["HW Code", hw_code.as_str()]),
                Row::new(vec!["Chip Name", chip_name.as_str()]),
                Row::new(vec!["SOC ID", socid.as_str()]),
                Row::new(vec!["MEID", meid.as_str()]),
                Row::new(vec!["Secure Boot (SBC)", sbc]),
                Row::new(vec!["Serial Link Auth (SLA)", sla]),
                Row::new(vec!["Download Agent Auth (DAA)", daa]),
            ];
            let table = Table::new(rows, [Constraint::Percentage(45), Constraint::Percentage(55)])
                .block(
                    Block::default()
                        .borders(Borders::BOTTOM)
                        .border_style(ctx.theme.style_border(self.partition_list.is_focused()))
                        .padding(Padding::horizontal(Self::HIGHLIGHT_SYMBOL.len() as u16)),
                )
                .column_spacing(1)
                .style(Style::default().fg(ctx.theme.text));

            frame.render_widget(table, table_area);
        }

        self.partition_list.render(list_area, frame.buffer_mut(), &ctx.theme);
    }

    fn render_slot_mode(&self, frame: &mut Frame<'_>, inner: Rect, ctx: &AppCtx) {
        if inner.width < 24 || inner.height < 10 {
            return;
        }

        let panel_width = inner.width.saturating_sub(4).min(60);
        let note_width = panel_width.max(1) as usize;
        let notes = [
            ("Slot changes update boot-control metadata in misc via DA.", ctx.theme.style_muted()),
            (
                "Ensure the target slot contains a bootable system before switching.",
                Style::default().fg(ctx.theme.warning),
            ),
        ];
        let note_rows: u16 = notes
            .iter()
            .map(|(text, _)| UnicodeWidthStr::width(*text).max(1).div_ceil(note_width) as u16)
            .sum();

        let container = inner.centered_fixed(panel_width, 12 + note_rows);
        let [card_area, _, buttons_area, _, notes_area] = Layout::vertical([
            Constraint::Length(7),
            Constraint::Length(1),
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .areas(container);

        let (conn_label, conn_style) = match self.status {
            DeviceStatus::Disconnected => ("Disconnected", ctx.theme.style_muted()),
            DeviceStatus::Connecting => (
                "Connecting...",
                Style::default().fg(ctx.theme.warning).add_modifier(Modifier::BOLD),
            ),
            DeviceStatus::Connected(_) => (
                "Connected",
                Style::default().fg(ctx.theme.success).add_modifier(Modifier::BOLD),
            ),
        };

        let (current_label, current_style) = if let Some(slot) = &self.active_slot {
            (
                format!("Slot {slot}"),
                Style::default().fg(ctx.theme.success).add_modifier(Modifier::BOLD),
            )
        } else if matches!(self.status, DeviceStatus::Connected(_)) {
            (
                "Unknown".to_string(),
                Style::default().fg(ctx.theme.warning).add_modifier(Modifier::BOLD),
            )
        } else {
            ("Not connected".to_string(), ctx.theme.style_muted())
        };

        let (target_label, target_style) = match &self.slot_target {
            Some(slot) => {
                let name = slot_label(slot);
                if self.active_slot.as_deref() == Some(name) {
                    (
                        format!("Slot {name} (active)"),
                        Style::default().fg(ctx.theme.warning).add_modifier(Modifier::BOLD),
                    )
                } else {
                    (
                        format!("Slot {name}"),
                        Style::default().fg(ctx.theme.info).add_modifier(Modifier::BOLD),
                    )
                }
            }
            None => ("Not selected".to_string(), ctx.theme.style_muted()),
        };

        let status_lines = vec![
            Line::from(vec![
                Span::styled(format!("{:<21}", "Device Status"), ctx.theme.style_muted()),
                Span::styled(conn_label, conn_style),
            ]),
            Line::from(vec![
                Span::styled(format!("{:<21}", "Current Active Slot"), ctx.theme.style_muted()),
                Span::styled(current_label, current_style),
            ]),
            Line::from(vec![
                Span::styled(format!("{:<21}", "Selected Target"), ctx.theme.style_muted()),
                Span::styled(target_label, target_style),
            ]),
        ];

        frame.render_widget(Clear, card_area);
        frame.render_widget(
            Paragraph::new(status_lines).wrap(Wrap { trim: true }).block(
                Block::default()
                    .title(Line::from(Span::styled(
                        " Boot Slot Status ",
                        ctx.theme.style_accent_bold(),
                    )))
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(ctx.theme.style_border(false))
                    .padding(Padding::new(2, 2, 1, 1))
                    .style(Style::default().bg(ctx.theme.background)),
            ),
            card_area,
        );

        let btn_width = 18u16.min(buttons_area.width.saturating_sub(2) / 2);
        let [_, slot_a_area, _, slot_b_area, _] = Layout::horizontal([
            Constraint::Fill(1),
            Constraint::Length(btn_width),
            Constraint::Length(2),
            Constraint::Length(btn_width),
            Constraint::Fill(1),
        ])
        .areas(buttons_area);

        self.render_slot_button(frame, slot_a_area, "A", BootPartition::A, ctx);
        self.render_slot_button(frame, slot_b_area, "B", BootPartition::B, ctx);

        let note_lines: Vec<Line<'_>> =
            notes.iter().map(|(text, style)| Line::from(Span::styled(*text, *style))).collect();
        frame.render_widget(
            Paragraph::new(note_lines).alignment(Alignment::Center).wrap(Wrap { trim: true }),
            notes_area,
        );
    }

    fn render_slot_button(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        key: &str,
        slot: BootPartition,
        ctx: &AppCtx,
    ) {
        let name = slot_label(&slot);
        let selected = self.slot_target.as_ref().map(slot_label) == Some(name);
        let active = self.active_slot.as_deref() == Some(name);
        let text =
            if active { format!("[{key}] Slot {name} *") } else { format!("[{key}] Slot {name}") };
        let style = if selected {
            ctx.theme.style_accent_bold()
        } else if active {
            Style::default().fg(ctx.theme.success)
        } else {
            ctx.theme.style_muted()
        };

        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(text).alignment(Alignment::Center).style(style).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(ctx.theme.style_border(selected))
                    .style(Style::default().bg(ctx.theme.background)),
            ),
            area,
        );
    }

    fn render_progress(&mut self, frame: &mut Frame<'_>, area: Rect, ctx: &AppCtx) {
        let block = Block::default().padding(Padding::top(1));
        frame.render_widget(block.clone(), area);
        self.progress_bar.render(block.inner(area), frame.buffer_mut(), &ctx.theme);
    }

    fn hints(&self) -> &'static str {
        if self.explorer.is_some() {
            "[↑/↓] Navigate • [Enter] Select • [Esc] Cancel"
        } else if let Some(picker) = &self.scatter_picker {
            picker.hints()
        } else if matches!(self.focused, FocusedPanel::PartitionMenu) {
            "[↑/↓] Navigate • [Space] Toggle • [Enter] Confirm • [Esc] Cancel"
        } else if self.slot_mode {
            "[A/B] Select slot • [Enter] Apply • [R] Refresh • [Esc] Back"
        } else if self.busy {
            "Operation in progress..."
        } else {
            "[↑/↓] Navigate • [Enter] Select"
        }
    }

    fn render_footer(&self, frame: &mut Frame<'_>, area: Rect, ctx: &AppCtx) {
        let area = Block::default().padding(Padding::new(1, 1, 1, 0)).inner(area);

        let badge = match self.status {
            DeviceStatus::Disconnected => Badge::Disconnected,
            DeviceStatus::Connecting => Badge::Connecting,
            DeviceStatus::Connected(_) => {
                Badge::from_activity(&self.activity, self.progress_bar.is_active())
            }
        };

        let indicator = ActivityIndicator::new(badge);

        // The indicator can change size based on the name, so we need to keep this in mind.
        let side = indicator.width().max(UnicodeWidthStr::width(self.current_time.as_str()) as u16);

        let [badge_area, hints_area, datetime_area] = Layout::horizontal([
            Constraint::Length(side),
            Constraint::Min(0),
            Constraint::Length(side),
        ])
        .areas(area);

        indicator.render(badge_area, frame.buffer_mut(), &ctx.theme);

        let footer = Footer::new(self.hints());
        let datetime_footer = Footer::new(&self.current_time).aligned(Alignment::Right);
        footer.render(hints_area, frame.buffer_mut(), &ctx.theme);
        datetime_footer.render(datetime_area, frame.buffer_mut(), &ctx.theme);
    }
}

impl Page for DevicePage {
    fn render(&mut self, frame: &mut Frame<'_>, ctx: &mut AppCtx) {
        let area = frame.area();
        let buf = frame.buffer_mut();

        if ctx.config.tui.show_stars {
            self.stars.compact = ctx.config.tui.compatibility_mode;

            self.stars.render(area, buf, &ctx.theme);
        }

        let [header, content, progress, footer] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(0),
            Constraint::Length(3),
            Constraint::Length(2),
        ])
        .margin(1)
        .areas(area);

        self.render_header(frame, header, ctx);
        self.render_content(frame, content, ctx);
        self.render_progress(frame, progress, ctx);
        self.render_footer(frame, footer, ctx);

        if let Some(explorer) = &mut self.explorer {
            let popup_area = area.centered_pct(80, 80);
            let buf = frame.buffer_mut();
            Clear.render(popup_area, buf);
            explorer.render(popup_area, buf, &ctx.theme);
        }
    }

    fn handle_input(&mut self, ctx: &mut AppCtx, key: KeyEvent) {
        #[cfg(target_os = "windows")]
        if key.kind != KeyEventKind::Press {
            return;
        }

        if let Some(explorer) = &mut self.explorer {
            match explorer.handle_key_event(key) {
                ExplorerResult::Selected(path) => {
                    self.explorer = None;
                    self.send(DeviceCommand::FileChosen(path));
                }
                ExplorerResult::Cancelled => {
                    self.explorer = None;
                    self.send(DeviceCommand::Cancel);
                }
                ExplorerResult::Pending => {}
            }
            return;
        }

        if let Some(picker) = &mut self.scatter_picker {
            match picker.handle_key_event(key) {
                ScatterPickerResult::Selected(path) => {
                    self.scatter_picker = None;
                    self.begin_scatter_review(ctx, path);
                }
                ScatterPickerResult::Cancelled => {
                    self.scatter_picker = None;
                }
                ScatterPickerResult::Pending => {}
            }
            return;
        }

        // After confirming scatter review, the device may still be disconnected and
        // the worker waits for BROM/Preloader. Allow Escape to cancel that pending
        // connection attempt instead of trapping input behind the busy guard.
        if self.pending_scatter.is_some() && key.code == KeyCode::Esc {
            self.pending_scatter = None;
            // Stop the waiting worker and drop its channel before returning to the menu.
            self.send(DeviceCommand::Shutdown);
            self.cmd_tx = None;
            self.event_rx = None;
            self.status = DeviceStatus::Disconnected;
            self.activity = Activity::Idle;
            self.progress_bar.reset();
            self.busy = false;
            self.reconnect = false;
            self.explorer = None;
            self.focused = FocusedPanel::Menu;
            self.scatter_picker = None;
            self.scatter_review_mode = false;
            self.scatter_items.clear();
            self.scatter_path = None;
            self.header_status = Some("Scatter flash cancelled.".into());
            return;
        }

        if self.busy {
            return;
        }

        match self.focused {
            FocusedPanel::Menu => self.handle_menu_input(ctx, key),
            FocusedPanel::PartitionMenu => self.handle_partition_input(ctx, key),
        }
    }

    fn on_enter(&mut self, ctx: &mut AppCtx) {
        self.reconnect = true;
        self.status = DeviceStatus::Disconnected;
        self.connect(ctx);
    }

    fn on_exit(&mut self, _ctx: &mut AppCtx) {
        self.send(DeviceCommand::Shutdown);
        self.cmd_tx = None;
        self.event_rx = None;
    }

    fn update(&mut self, ctx: &mut AppCtx) {
        self.process_events(ctx);

        if self.reconnect {
            self.connect(ctx);
        }

        self.stars.tick(ctx);
        self.progress_bar.tick(ctx);
        self.current_time = Self::now();
    }
}

const fn slot_label(slot: &BootPartition) -> &'static str {
    match slot {
        BootPartition::A => "A",
        BootPartition::B => "B",
    }
}
