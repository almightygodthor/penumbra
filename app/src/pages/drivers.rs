/*
    SPDX-License-Identifier: AGPL-3.0-or-later
    SPDX-FileCopyrightText: 2026 Shomy
*/

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph, Widget, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::app::{AppCtx, AppPage};
use crate::components::layout::MainLayout;
use crate::components::{Component, RectExt, Stars};
use crate::pages::Page;
use crate::themes::Theme;

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NoticeTone {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug)]
struct Notice {
    text: String,
    tone: NoticeTone,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Clone, Debug)]
struct DetectedDevice {
    name: String,
    instance_id: String,
    winusb_bound: bool,
}

#[derive(Clone, Debug, Default)]
struct DriverStatus {
    winusb_available: bool,
    devices: Vec<DetectedDevice>,
    details: String,
}

pub struct DriversPage {
    status: DriverStatus,
    notice: Option<Notice>,
    stars: Stars,
}

impl DriversPage {
    const FOOTER_HINTS: &'static str =
        "[R] Rescan   •   [I] Install / Reinstall via Zadig   •   [Esc] Back";

    pub fn new() -> Self {
        let mut page =
            Self { status: DriverStatus::default(), notice: None, stars: Stars::default() };
        page.scan();
        page
    }

    fn scan(&mut self) {
        #[cfg(target_os = "windows")]
        {
            self.status = Self::scan_windows();
            self.notice = if !self.status.details.is_empty() {
                None
            } else if self.status.devices.is_empty() {
                (!self.status.winusb_available).then(|| Notice {
                    text: "WinUSB is not installed. Press I to install it via Zadig.".into(),
                    tone: NoticeTone::Warning,
                })
            } else if self.status.devices.iter().any(|device| !device.winusb_bound) {
                Some(Notice {
                    text: "A MediaTek device is not bound to WinUSB. Press I to bind WinUSB via Zadig."
                        .into(),
                    tone: NoticeTone::Warning,
                })
            } else {
                None
            };
        }

        #[cfg(not(target_os = "windows"))]
        {
            self.status = DriverStatus::default();
            self.notice = None;
        }
    }

    #[cfg(target_os = "windows")]
    fn scan_windows() -> DriverStatus {
        // Use PowerShell's Plug-and-Play properties instead of relying on device names,
        // which vary by Windows version, USB mode, and installed driver.
        let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$winusb = Test-Path "$env:windir\System32\drivers\WinUSB.sys"
$devices = Get-PnpDevice -PresentOnly | Where-Object {
    $_.InstanceId -match 'VID_0E8D' -or $_.FriendlyName -match 'MediaTek|PreLoader|BROM'
}
$result = foreach ($d in $devices) {
    $service = (Get-PnpDeviceProperty -InstanceId $d.InstanceId -KeyName 'DEVPKEY_Device_Service').Data
    [pscustomobject]@{
        Name = $d.FriendlyName
        Id = $d.InstanceId
        Service = [string]$service
    }
}
[pscustomobject]@{ WinUsbAvailable = $winusb; Devices = @($result) } | ConvertTo-Json -Depth 5 -Compress
"#;

        let output = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                script,
            ])
            .output();

        let Ok(output) = output else {
            return DriverStatus {
                details: "Could not start PowerShell to query Plug and Play.".into(),
                ..DriverStatus::default()
            };
        };

        if !output.status.success() {
            return DriverStatus {
                details: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                ..DriverStatus::default()
            };
        }

        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
            return DriverStatus {
                details: "Windows returned an unreadable driver-status response.".into(),
                ..DriverStatus::default()
            };
        };

        let winusb_available = json["WinUsbAvailable"].as_bool().unwrap_or(false);
        let devices = json["Devices"].as_array().cloned().unwrap_or_default();
        let mut detected = Vec::with_capacity(devices.len());

        for device in devices {
            let name = device["Name"].as_str().unwrap_or("Unknown MediaTek device").to_string();
            let instance_id = device["Id"].as_str().unwrap_or_default().to_string();
            let service = device["Service"].as_str().unwrap_or_default();
            detected.push(DetectedDevice {
                name,
                instance_id,
                winusb_bound: service.eq_ignore_ascii_case("WinUSB"),
            });
        }

        DriverStatus { winusb_available, devices: detected, details: String::new() }
    }

    fn open_zadig(&mut self) {
        #[cfg(target_os = "windows")]
        {
            const ZADIG_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/zadig.exe"));
            if ZADIG_BYTES.is_empty() {
                self.notice = Some(Notice {
                    text: "This build does not contain Zadig. Use the official Windows stable release build."
                        .into(),
                    tone: NoticeTone::Warning,
                });
                return;
            }

            let Some(temp_dir) = std::env::var_os("TEMP").map(std::path::PathBuf::from) else {
                self.notice = Some(Notice {
                    text: "Windows TEMP directory could not be found.".into(),
                    tone: NoticeTone::Error,
                });
                return;
            };
            let app_temp = temp_dir.join("Antumbra");
            let path = app_temp.join("zadig.exe");
            if let Err(error) =
                std::fs::create_dir_all(&app_temp).and_then(|_| std::fs::write(&path, ZADIG_BYTES))
            {
                self.notice = Some(Notice {
                    text: format!("Could not extract embedded Zadig: {error}"),
                    tone: NoticeTone::Error,
                });
                return;
            }

            // Zadig needs administrator privileges to install or replace a USB driver.
            // Use ShellExecute's "runas" verb via PowerShell so Windows displays the
            // normal UAC consent prompt instead of returning ERROR_ELEVATION_REQUIRED.
            let escaped_path = path.to_string_lossy().replace('\'', "''");
            let command = format!("Start-Process -FilePath '{escaped_path}' -Verb RunAs");
            match std::process::Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-Command",
                    &command,
                ])
                .output()
            {
                Ok(output) if output.status.success() => {
                    self.notice = Some(Notice {
                        text: "Zadig launch requested. Approve the UAC prompt, then verify the selected MediaTek USB device."
                            .into(),
                        tone: NoticeTone::Info,
                    });
                }
                Ok(output) => {
                    let error = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    let text = if error.is_empty() {
                        format!(
                            "Windows could not start Zadig (PowerShell exit {}).",
                            output.status
                        )
                    } else {
                        format!("Could not launch elevated Zadig: {error}")
                    };
                    self.notice = Some(Notice { text, tone: NoticeTone::Error });
                }
                Err(error) => {
                    self.notice = Some(Notice {
                        text: format!("Could not request administrator access for Zadig: {error}"),
                        tone: NoticeTone::Error,
                    });
                }
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            self.notice = Some(Notice {
                text: "Zadig is available only on Windows.".into(),
                tone: NoticeTone::Warning,
            });
        }
    }

    fn summary_lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        let (winusb_label, winusb_style) = if !cfg!(target_os = "windows") {
            ("Windows only", theme.style_muted())
        } else if self.status.winusb_available {
            ("Installed", Style::default().fg(theme.success).add_modifier(Modifier::BOLD))
        } else {
            ("Not installed", Style::default().fg(theme.warning).add_modifier(Modifier::BOLD))
        };

        let total = self.status.devices.len();
        let bound = self.status.devices.iter().filter(|device| device.winusb_bound).count();

        let (devices_label, devices_style) = if !cfg!(target_os = "windows") {
            ("Unavailable".to_string(), theme.style_muted())
        } else if !self.status.details.is_empty() {
            (
                "Scan failed".to_string(),
                Style::default().fg(theme.error).add_modifier(Modifier::BOLD),
            )
        } else if total == 0 {
            ("None detected".to_string(), theme.style_muted())
        } else if bound == total {
            (
                format!("{total} detected (WinUSB ready)"),
                Style::default().fg(theme.success).add_modifier(Modifier::BOLD),
            )
        } else {
            (
                format!("{total} detected ({bound}/{total} using WinUSB)"),
                Style::default().fg(theme.warning).add_modifier(Modifier::BOLD),
            )
        };

        vec![
            Line::from(vec![
                Span::styled(format!("{:<20}", "WinUSB Driver"), theme.style_muted()),
                Span::styled(winusb_label, winusb_style),
            ]),
            Line::from(vec![
                Span::styled(format!("{:<20}", "MediaTek Devices"), theme.style_muted()),
                Span::styled(devices_label, devices_style),
            ]),
        ]
    }

    fn device_section(&self, theme: &Theme) -> (Vec<Line<'static>>, Alignment) {
        if !cfg!(target_os = "windows") {
            return (
                vec![
                    Line::from(Span::styled(
                        "Driver management is available only on Windows.",
                        theme.style_text(),
                    )),
                    Line::from(Span::styled(
                        "Linux and macOS use native USB permissions.",
                        theme.style_muted(),
                    )),
                ],
                Alignment::Center,
            );
        }

        if !self.status.details.is_empty() {
            return (
                vec![
                    Line::from(Span::styled(
                        "Unable to query Windows Plug and Play devices.",
                        Style::default().fg(theme.error).add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        self.status.details.clone(),
                        Style::default().fg(theme.error),
                    )),
                ],
                Alignment::Center,
            );
        }

        if self.status.devices.is_empty() {
            return (
                vec![
                    Line::from(Span::styled("No MediaTek USB device detected.", theme.style_text())),
                    Line::from(Span::styled(
                        "Connect the device in Preloader or BROM mode, then press R to rescan.",
                        theme.style_muted(),
                    )),
                ],
                Alignment::Center,
            );
        }

        let mut lines = Vec::new();
        for (idx, device) in self.status.devices.iter().enumerate() {
            if idx > 0 {
                lines.push(Line::from(""));
            }

            let status_color = if device.winusb_bound { theme.success } else { theme.warning };
            let status_text =
                if device.winusb_bound { "WinUSB bound" } else { "WinUSB not bound" };

            lines.push(Line::from(vec![
                Span::styled("• ", Style::default().fg(status_color).add_modifier(Modifier::BOLD)),
                Span::styled(
                    device.name.clone(),
                    Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled("  —  ", theme.style_muted()),
                Span::styled(
                    status_text,
                    Style::default().fg(status_color).add_modifier(Modifier::BOLD),
                ),
            ]));

            if !device.instance_id.is_empty() {
                let id = format!("ID: {}", device.instance_id);
                lines.push(Line::from(Span::styled(id, theme.style_muted())));
            }
        }

        (lines, Alignment::Left)
    }
}

impl Page for DriversPage {
    fn update(&mut self, ctx: &mut AppCtx) {
        self.stars.tick(ctx);
    }

    fn render(&mut self, frame: &mut Frame<'_>, ctx: &mut AppCtx) {
        let area = frame.area();
        let buf = frame.buffer_mut();

        if ctx.config.tui.show_stars {
            self.stars.compact = ctx.config.tui.compatibility_mode;
            self.stars.render(area, buf, &ctx.theme);
        }

        MainLayout::new().with_footer(Self::FOOTER_HINTS).render(
            area,
            buf,
            &ctx.theme,
            |content_area, buf| {
                if content_area.width < 16 || content_area.height < 10 {
                    return;
                }

                let panel_width = content_area.width.saturating_sub(4).min(76);
                let inner_width = panel_width.saturating_sub(6);

                let summary_lines = self.summary_lines(&ctx.theme);
                let summary_height = wrapped_rows(&summary_lines, inner_width) + 4;

                let (device_lines, device_alignment) = self.device_section(&ctx.theme);
                let devices_height = (wrapped_rows(&device_lines, inner_width) + 4).max(6);

                let notice_rows = self.notice.as_ref().map_or(0, |notice| {
                    wrapped_rows(&[Line::from(notice.text.as_str())], panel_width.saturating_sub(2))
                });
                let notice_section_height = if notice_rows > 0 { 1 + notice_rows } else { 0 };

                let desired_height =
                    1 + 1 + summary_height + 1 + devices_height + notice_section_height;
                let panel_area = content_area.centered_fixed(panel_width, desired_height);

                let (title_area, summary_area, devices_area, notice_area) = if notice_rows > 0 {
                    let [title, _, summary, _, devices, _, notice] = Layout::vertical([
                        Constraint::Length(1),
                        Constraint::Length(1),
                        Constraint::Length(summary_height),
                        Constraint::Length(1),
                        Constraint::Min(4),
                        Constraint::Length(1),
                        Constraint::Length(notice_rows),
                    ])
                    .areas(panel_area);
                    (title, summary, devices, Some(notice))
                } else {
                    let [title, _, summary, _, devices] = Layout::vertical([
                        Constraint::Length(1),
                        Constraint::Length(1),
                        Constraint::Length(summary_height),
                        Constraint::Length(1),
                        Constraint::Min(4),
                    ])
                    .areas(panel_area);
                    (title, summary, devices, None)
                };

                Widget::render(
                    Paragraph::new("USB DRIVER MANAGER")
                        .alignment(Alignment::Center)
                        .style(ctx.theme.style_title()),
                    title_area,
                    buf,
                );

                render_card(
                    summary_area,
                    buf,
                    "System Summary",
                    summary_lines,
                    Alignment::Left,
                    &ctx.theme,
                );
                render_card(
                    devices_area,
                    buf,
                    "MediaTek USB Devices",
                    device_lines,
                    device_alignment,
                    &ctx.theme,
                );

                if let (Some(notice), Some(notice_rect)) = (&self.notice, notice_area) {
                    let tone_color = match notice.tone {
                        NoticeTone::Info => ctx.theme.info,
                        NoticeTone::Warning => ctx.theme.warning,
                        NoticeTone::Error => ctx.theme.error,
                    };
                    Clear.render(notice_rect, buf);
                    Widget::render(
                        Paragraph::new(notice.text.as_str())
                            .alignment(Alignment::Center)
                            .wrap(Wrap { trim: true })
                            .style(Style::default().fg(tone_color))
                            .block(Block::default().style(Style::default().bg(ctx.theme.background))),
                        notice_rect,
                        buf,
                    );
                }
            },
        );
    }

    fn handle_input(&mut self, ctx: &mut AppCtx, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Backspace => ctx.change_page(AppPage::Welcome),
            KeyCode::Char('r') | KeyCode::Char('R') => self.scan(),
            KeyCode::Char('i') | KeyCode::Char('I') => self.open_zadig(),
            _ => {}
        }
    }
}

fn panel_block(title: &str, theme: &Theme) -> Block<'static> {
    Block::default()
        .title(Line::from(Span::styled(format!(" {title} "), theme.style_accent_bold())))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.style_border(false))
        .padding(Padding::new(2, 2, 1, 1))
        .style(Style::default().bg(theme.background))
}

fn render_card(
    area: Rect,
    buf: &mut Buffer,
    title: &str,
    lines: Vec<Line<'_>>,
    alignment: Alignment,
    theme: &Theme,
) {
    Clear.render(area, buf);
    let paragraph = Paragraph::new(Text::from(lines))
        .alignment(alignment)
        .wrap(Wrap { trim: true })
        .block(panel_block(title, theme));
    Widget::render(paragraph, area, buf);
}

fn wrapped_rows(lines: &[Line<'_>], max_width: u16) -> u16 {
    let width = max_width.max(1) as usize;
    lines
        .iter()
        .map(|line| {
            let line_width: usize =
                line.spans.iter().map(|span| UnicodeWidthStr::width(span.content.as_ref())).sum();
            line_width.max(1).div_ceil(width) as u16
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use ratatui::text::Line;

    use super::wrapped_rows;

    #[test]
    fn wrapped_rows_counts_empty_single_and_wrapped_lines() {
        let lines = vec![Line::from(""), Line::from("short"), Line::from("abcdefghij")];
        assert_eq!(wrapped_rows(&lines, 5), 4);
    }
}
