//! The damage meter's window: who dealt how much and with what, the hits as they land, and the
//! recording to take to a calculator.
//!
//! It shows everything recorded since it was last cleared. Where a fight starts and ends is
//! the player's to say, with the record and clear buttons: a pause in the hits is as often a
//! part of the fight as the end of it.
//!
//! It is a window of its own rather than part of the main one, which is small and fixed in
//! size, so it can sit beside the game or on another screen while playing.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::Local;
use egui::{
    Color32, ProgressBar, RichText, Sense, ViewportBuilder, ViewportClass, ViewportCommand,
    ViewportId, WindowLevel,
};
use egui_extras::{Column, TableBuilder};
use egui_file_dialog::FileDialog;
use egui_material_icons::icons;

use super::meter::{CharacterTotal, Row, RowKind, Summary};
use super::{Recorder, recorder};

/// How often the window redraws while open, so new hits appear without input.
const REFRESH: Duration = Duration::from_millis(250);
/// How long the outcome of copying or saving stays on screen.
const NOTICE_TIME: Duration = Duration::from_secs(4);

const CRIT_COLOR: Color32 = Color32::from_rgb(0xff, 0xc1, 0x4d);
const WARNING_COLOR: Color32 = Color32::from_rgb(0xe0, 0x6c, 0x6c);
const BAR_COLORS: [Color32; 5] = [
    Color32::from_rgb(0x4f, 0x8f, 0xd6),
    Color32::from_rgb(0x57, 0xa8, 0x6b),
    Color32::from_rgb(0xc9, 0x8a, 0x3c),
    Color32::from_rgb(0xa8, 0x6c, 0xc4),
    Color32::from_rgb(0x7a, 0x7f, 0x8a),
];

#[derive(Default)]
pub struct RotationUi {
    open: bool,
    always_on_top: bool,
    /// Only the characters' bars: for keeping an eye on while playing.
    compact: bool,
    /// The characters whose kinds of hits are listed.
    expanded: HashSet<String>,
    save_dialog: Option<FileDialog>,
    /// What the last copy or save came to, and when.
    notice: Option<(Instant, String)>,
}

fn thousands(value: f64) -> String {
    let digits = format!("{:.0}", value.abs());
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A number in three digits or so: 17.0M, 353k, 842.
fn short(value: f64) -> String {
    match value.abs() {
        v if v >= 999_950.0 => format!("{:.1}M", value / 1e6),
        v if v >= 9_995.0 => format!("{:.0}k", value / 1e3),
        v if v >= 999.5 => format!("{:.1}k", value / 1e3),
        _ => format!("{value:.0}"),
    }
}

/// What the meter reads the game with, for whoever wonders why a hit has no name: shown when
/// the status is pointed at.
fn about(game_version: &str, data_serial: u64) -> String {
    format!(
        "Reads the traffic of game version {game_version}.\n\
         Names of hits: data set {data_serial}. A newer set is fetched when the app starts."
    )
}

fn percent(part: f64, whole: f64) -> f64 {
    if whole > 0.0 {
        100.0 * part / whole
    } else {
        0.0
    }
}

impl RotationUi {
    /// The meter's entry in the main window.
    pub fn section(&mut self, ui: &mut egui::Ui) {
        ui.vertical(|ui| {
            egui::Sides::new().show(
                ui,
                |ui| {
                    ui.label(RichText::new("Damage Meter").size(18.));
                    ui.label(icons::ICON_HELP).on_hover_text(
                        "Shows the damage your team deals while the capture runs, and records \
                         it as a rotation for a damage calculator.",
                    );
                },
                |ui| {
                    let (icon, hint) = if self.open {
                        (icons::ICON_CLOSE, "Close the meter's window")
                    } else {
                        (icons::ICON_OPEN_IN_NEW, "Open the meter's window")
                    };
                    if ui.button(icon).on_hover_text(hint).clicked() {
                        self.open = !self.open;
                    }
                },
            );
        });
    }

    /// Draws the meter's window, if it is open.
    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }

        let builder = ViewportBuilder::default()
            .with_title("Irminsul - Damage Meter")
            .with_inner_size([620., 560.])
            .with_min_inner_size([320., 160.]);
        let id = ViewportId::from_hash_of("rotation");
        ctx.show_viewport_immediate(id, builder, |ctx, class| {
            ctx.request_repaint_after(REFRESH);

            if class == ViewportClass::Embedded {
                // A backend that cannot open a second window: one inside the main window.
                let mut open = true;
                egui::Window::new("Damage Meter")
                    .open(&mut open)
                    .default_size([600., 400.])
                    .show(ctx, |ui| self.draw(ui));
                self.open = open;
            } else {
                if ctx.input(|input| input.viewport().close_requested()) {
                    self.open = false;
                }
                egui::CentralPanel::default().show(ctx, |ui| self.draw(ui));
            }

            if let Some(dialog) = &mut self.save_dialog {
                dialog.update(ctx);
                if let Some(path) = dialog.take_picked() {
                    self.save_dialog = None;
                    self.save(path);
                }
            }
        });
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        // The recorder stays locked while it is drawn; the monitor waits that out with its
        // next command, about a millisecond.
        match recorder().as_mut() {
            Some(recorder) => self.contents(ui, recorder),
            None => {
                ui.label("The damage meter could not start; see the log for the reason.");
            }
        }
    }

    fn contents(&mut self, ui: &mut egui::Ui, recorder: &mut Recorder) {
        self.toolbar(ui, recorder);

        let lost_packets = recorder.lost_packets();
        let status = if recorder.is_recording() {
            "Recording"
        } else {
            "Paused"
        };
        let about = about(recorder.game_version(), recorder.data_serial());
        let rows = recorder.rows();
        let summary = Summary::of(rows);

        if !self.compact {
            ui.separator();
            ui.label(status).on_hover_text(about);
            if lost_packets > 0 {
                ui.colored_label(
                    WARNING_COLOR,
                    format!(
                        "The capture missed {lost_packets} packets from the game since it \
                         started: hits may be missing."
                    ),
                );
            }
        }

        ui.separator();
        if summary.hits == 0 {
            ui.label(
                "No hits yet. The capture has to be running before the game connects; hits \
                 appear here as they land.",
            );
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("{} damage", thousands(summary.damage)));
            ui.label(format!("{} dps", thousands(summary.dps())));
            ui.label(format!("{:.1} s", summary.seconds));
            ui.label(format!("{} hits", summary.hits));
        });
        for (index, character) in summary.characters.iter().enumerate() {
            let color = BAR_COLORS[index.min(BAR_COLORS.len() - 1)];
            self.character(ui, &summary, character, color);
        }

        if !self.compact {
            ui.separator();
            hit_table(ui, rows);
        }
    }

    /// A character's bar, and under it its kinds of hits when it is expanded.
    fn character(
        &mut self,
        ui: &mut egui::Ui,
        summary: &Summary,
        character: &CharacterTotal,
        color: Color32,
    ) {
        let share = percent(character.damage, summary.damage);
        let text = format!(
            "{}   {}   {:.1}%   {} dps   crit {:.0}%",
            character.character,
            short(character.damage),
            share,
            short(character.damage / summary.seconds.max(1.0)),
            percent(character.crits as f64, character.hits as f64),
        );
        let bar = ProgressBar::new((share / 100.0) as f32)
            .fill(color)
            .text(RichText::new(text).color(Color32::WHITE));
        let response = ui.add(bar).interact(Sense::click());
        if self.compact {
            return;
        }
        if response
            .on_hover_text("Click to list this character's hits by kind")
            .clicked()
            && !self.expanded.remove(&character.character)
        {
            self.expanded.insert(character.character.clone());
        }
        if !self.expanded.contains(&character.character) {
            return;
        }

        egui::Grid::new(("rotation_skills", &character.character))
            .num_columns(6)
            .striped(true)
            .show(ui, |ui| {
                for title in ["", "Hits", "Crit", "Damage", "Share", "Highest"] {
                    ui.weak(title);
                }
                ui.end_row();
                for skill in &character.skills {
                    ui.label(&skill.what);
                    ui.label(skill.hits.to_string());
                    ui.label(format!(
                        "{:.0}%",
                        percent(skill.crits as f64, skill.hits as f64)
                    ));
                    ui.label(thousands(skill.damage));
                    ui.label(format!("{:.1}%", percent(skill.damage, character.damage)));
                    ui.label(thousands(f64::from(skill.max)));
                    ui.end_row();
                }
            });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, recorder: &mut Recorder) {
        ui.horizontal(|ui| {
            let recording = recorder.is_recording();
            let (icon, hint) = if recording {
                (icons::ICON_PAUSE, "Pause recording")
            } else {
                (icons::ICON_FIBER_MANUAL_RECORD, "Record")
            };
            if ui.button(icon).on_hover_text(hint).clicked() {
                recorder.set_recording(!recording);
            }
            if ui
                .button(icons::ICON_DELETE)
                .on_hover_text("Clear what was recorded")
                .clicked()
            {
                recorder.clear();
            }

            ui.separator();
            let has_hits = recorder.rows().iter().any(|row| row.kind == RowKind::Hit);
            ui.add_enabled_ui(has_hits, |ui| {
                if ui
                    .button(icons::ICON_CONTENT_PASTE_GO)
                    .on_hover_text("Copy the recording, as a rotation for a calculator")
                    .clicked()
                {
                    ui.ctx().copy_text(recorder.export());
                    self.notify("Copied to the clipboard".to_owned());
                }
                if ui
                    .button(icons::ICON_DOWNLOAD)
                    .on_hover_text("Save the recording to a file")
                    .clicked()
                {
                    let name = format!("rotation_{}.json", Local::now().format("%Y-%m-%d_%H-%M"));
                    let mut dialog = FileDialog::new()
                        .add_file_filter_extensions("JSON files", vec!["json"])
                        .default_file_name(&name);
                    dialog.save_file();
                    self.save_dialog = Some(dialog);
                }
            });

            ui.separator();
            if ui.checkbox(&mut self.always_on_top, "On top").changed() {
                let level = if self.always_on_top {
                    WindowLevel::AlwaysOnTop
                } else {
                    WindowLevel::Normal
                };
                ui.ctx()
                    .send_viewport_cmd(ViewportCommand::WindowLevel(level));
            }
            ui.checkbox(&mut self.compact, "Compact")
                .on_hover_text("Only the characters' bars");

            if let Some((at, text)) = &self.notice
                && at.elapsed() < NOTICE_TIME
            {
                ui.label(text);
            }
        });
    }

    fn notify(&mut self, text: String) {
        self.notice = Some((Instant::now(), text));
    }

    fn save(&mut self, path: PathBuf) {
        let Some(json) = recorder().as_mut().map(|recorder| recorder.export()) else {
            return;
        };
        match fs::write(&path, json) {
            Ok(()) => {
                let name = path.file_name().unwrap_or(path.as_os_str());
                self.notify(format!("Saved {}", name.to_string_lossy()));
            }
            Err(e) => {
                tracing::error!("saving the rotation to {path:?} failed: {e}");
                self.notify(format!("Could not save: {e}"));
            }
        }
    }
}

fn hit_table(ui: &mut egui::Ui, rows: &[Row]) {
    let hits: Vec<&Row> = rows.iter().filter(|row| row.kind == RowKind::Hit).collect();
    let origin = hits.first().map_or(0.0, |row| row.t);
    TableBuilder::new(ui)
        .striped(true)
        .stick_to_bottom(true)
        .column(Column::exact(52.))
        .column(Column::exact(96.))
        .column(Column::remainder().clip(true))
        .column(Column::exact(86.))
        .column(Column::exact(108.))
        .header(18., |mut header| {
            for title in ["Time", "Character", "Hit", "Damage", "Element"] {
                header.col(|ui| {
                    ui.strong(title);
                });
            }
        })
        .body(|body| {
            body.rows(18., hits.len(), |mut table_row| {
                let row = hits[table_row.index()];
                table_row.col(|ui| {
                    ui.label(format!("{:.2}", row.t - origin));
                });
                table_row.col(|ui| {
                    ui.label(&row.character);
                });
                table_row.col(|ui| {
                    let text = RichText::new(&row.what);
                    match &row.unresolved {
                        // Not in the hit table: say what the hit said about itself.
                        Some(unresolved) => ui
                            .label(text.color(WARNING_COLOR))
                            .on_hover_text(unresolved),
                        None => {
                            // The game's own terms for the hit.
                            let terms: Vec<&str> = row
                                .talents
                                .iter()
                                .chain(&row.tag)
                                .chain(&row.tags)
                                .map(String::as_str)
                                .collect();
                            ui.label(text).on_hover_text(terms.join(", "))
                        }
                    };
                });
                table_row.col(|ui| {
                    let text = RichText::new(thousands(f64::from(row.damage)));
                    ui.label(if row.crit {
                        text.color(CRIT_COLOR).strong()
                    } else {
                        text
                    });
                });
                table_row.col(|ui| {
                    match row.reaction {
                        Some(reaction) => ui.label(format!("{} ({})", row.element, reaction.name())),
                        None => ui.label(row.element),
                    };
                });
            });
        });
}

#[cfg(test)]
mod tests {
    use egui::epaint::Shape;

    use super::super::events::testing::{HitSpec, cast, hit};
    use super::*;

    const ZIBAI_ENTITY: u32 = 0x0800_0008;
    const LINNEA_ENTITY: u32 = 0x0800_0002;

    fn collect(shape: &Shape, texts: &mut Vec<String>) {
        match shape {
            Shape::Text(text) => texts.push(text.galley.text().to_owned()),
            Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, texts)),
            _ => {}
        }
    }

    /// Everything a frame writes on screen, one piece of text per line.
    fn drawn(mut draw: impl FnMut(&egui::Context)) -> String {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(620., 560.),
            )),
            ..Default::default()
        };
        // Twice: tables and grids only measure in their first frame.
        let _ = ctx.run(input.clone(), &mut draw);
        let output = ctx.run(input, &mut draw);

        let mut texts = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut texts);
        }
        texts.join("\n")
    }

    fn feed(recorder: &mut Recorder, t: f64, command: (u16, Vec<u8>)) {
        recorder.on_command(command.0, &command.1, t);
    }

    fn normal(entity: u32, damage: f32) -> (u16, Vec<u8>) {
        hit(HitSpec {
            damage,
            anim_event: Some("ATK01"),
            ..HitSpec::by(entity)
        })
    }

    /// Zibai and Linnea hitting over two and a half seconds.
    fn played() -> Recorder {
        let mut recorder = Recorder::new().unwrap();
        feed(&mut recorder, 0.0, cast(ZIBAI_ENTITY, 11261));
        feed(&mut recorder, 0.0, cast(LINNEA_ENTITY, 11301));
        feed(&mut recorder, 1.0, normal(ZIBAI_ENTITY, 1000.0));
        feed(&mut recorder, 2.0, normal(LINNEA_ENTITY, 500.0));
        feed(&mut recorder, 3.5, normal(ZIBAI_ENTITY, 2500.0));
        recorder
    }

    fn window_text(window: &mut RotationUi, recorder: &mut Recorder) -> String {
        drawn(|ctx| {
            egui::CentralPanel::default().show(ctx, |ui| window.contents(ui, recorder));
        })
    }

    fn assert_shows(text: &str, expected: &[&str]) {
        for expected in expected {
            assert!(text.contains(expected), "{expected:?} is not in:\n{text}");
        }
    }

    #[test]
    fn numbers_are_grouped_in_thousands_or_shortened() {
        assert_eq!(thousands(0.0), "0");
        assert_eq!(thousands(999.4), "999");
        assert_eq!(thousands(1000.0), "1,000");
        assert_eq!(thousands(17344340.0), "17,344,340");

        assert_eq!(short(842.0), "842");
        assert_eq!(short(1234.0), "1.2k");
        assert_eq!(short(353_400.0), "353k");
        assert_eq!(short(17_009_625.0), "17.0M");
        assert_eq!(short(999_960.0), "1.0M");
    }

    #[test]
    fn what_the_game_is_read_with_is_said_when_the_status_is_pointed_at() {
        assert_eq!(
            about("7.2", 2),
            "Reads the traffic of game version 7.2.\n\
             Names of hits: data set 2. A newer set is fetched when the app starts."
        );

        // Not in the window itself.
        let mut recorder = played();
        let text = window_text(&mut RotationUi::default(), &mut recorder);
        assert!(
            !text.contains("game version") && !text.contains("data set"),
            "{text}"
        );
    }

    #[test]
    fn the_window_shows_what_was_recorded_by_character() {
        let mut recorder = played();
        recorder.set_lost_packets(3);
        let mut window = RotationUi::default();
        let text = window_text(&mut window, &mut recorder);

        assert_shows(
            &text,
            &[
                "Recording",
                "The capture missed 3 packets",
                "4,000 damage",
                "1,600 dps",
                "2.5 s",
                "3 hits",
                "Zibai   3.5k   87.5%   1.4k dps   crit 100%",
                "Linnea   500   12.5%   200 dps   crit 100%",
                // The hits themselves, under the titles of their columns.
                "Time",
                "Element",
                "1-Hit DMG",
                "0.00",
                "2.50",
            ],
        );
        // They are always there: no heading to fold them under.
        assert!(!text.contains("Hits"), "{text}");
        // A character's kinds of hits are listed when asked for.
        assert!(!text.contains("Highest"), "{text}");
    }

    #[test]
    fn a_pause_in_the_fighting_is_part_of_what_was_recorded() {
        // A minute without a hit, as a boss going out of reach makes: it is one recording
        // until it is cleared.
        let mut recorder = played();
        feed(&mut recorder, 63.5, normal(ZIBAI_ENTITY, 700.0));
        let mut window = RotationUi::default();
        let text = window_text(&mut window, &mut recorder);

        assert_shows(&text, &["4,700 damage", "62.5 s", "4 hits"]);
    }

    #[test]
    fn a_characters_kinds_of_hits_are_listed_when_it_is_expanded() {
        let mut recorder = played();
        let mut window = RotationUi::default();
        window.expanded.insert("Zibai".to_owned());
        let text = window_text(&mut window, &mut recorder);

        // One kind, with its number of hits, its damage and its highest hit.
        assert_shows(&text, &["Highest", "3,500", "2,500", "100.0%"]);
    }

    #[test]
    fn compact_is_only_the_bars() {
        let mut recorder = played();
        let mut window = RotationUi {
            compact: true,
            ..RotationUi::default()
        };
        window.expanded.insert("Zibai".to_owned());
        let text = window_text(&mut window, &mut recorder);

        assert_shows(&text, &["4,000 damage", "Zibai   3.5k", "Linnea   500"]);
        for hidden in ["Recording", "Highest", "Element"] {
            assert!(!text.contains(hidden), "{hidden:?} is in:\n{text}");
        }
    }

    #[test]
    fn the_window_opens_from_the_main_window_and_says_when_it_has_nothing() {
        let mut window = RotationUi::default();
        let text = drawn(|ctx| {
            egui::CentralPanel::default().show(ctx, |ui| window.section(ui));
            window.show(ctx);
        });
        assert!(!text.contains("No hits yet"), "closed, yet drawn:\n{text}");

        // A test context cannot open windows, so this is the one inside the main window. No
        // other test touches the shared recorder: it is empty.
        window.open = true;
        let text = drawn(|ctx| {
            egui::CentralPanel::default().show(ctx, |ui| window.section(ui));
            window.show(ctx);
        });
        assert_shows(&text, &["Damage Meter", "No hits yet"]);
    }

    #[test]
    fn a_hit_reaction_is_shown_alongside_its_element() {
        let mut recorder = played();
        feed(
            &mut recorder,
            4.0,
            hit(HitSpec {
                element: 5,
                reaction: 7,
                anim_event: Some("ATK01"),
                ..HitSpec::by(ZIBAI_ENTITY)
            }),
        );
        let text = window_text(&mut RotationUi::default(), &mut recorder);
        assert_shows(&text, &["Cryo (Melt)"]);
    }
}
