use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Context;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Key, Rect, RichText, Sense, Stroke, Ui, pos2,
    text::{LayoutJob, TextFormat, TextWrapping},
    vec2,
};
use rust_torrent::{
    engine::{self, Engine, EngineConfig, TorrentDetails, TorrentId, TorrentRow, TorrentState},
    instance::{self, HandOver, Instance},
};

use crate::fmt::{Bytes, Eta};

mod autostart;
mod open_urls;
mod settings;
mod theme;
mod update;
use settings::Settings;
use theme::Palette;
use update::Updater;

type Inbox = Arc<Mutex<Option<Vec<TorrentRow>>>>;

const ROW_H: f32 = 36.0;
const HEAD_H: f32 = 28.0;
const PAD: f32 = 13.0;
const GAP: f32 = 12.0;
/// Progress, Download, Upload and ETA; the name column takes what is left.
const COLS: [f32; 4] = [140.0, 84.0, 84.0, 64.0];
const TABS_H: f32 = 33.0;
const INSPECTOR_BODY_H: f32 = 125.0;
const STATUS_H: f32 = 28.0;
const TOOL_W: f32 = 28.0;
const TOOL_H: f32 = 27.0;
const KEY_W: f32 = 96.0;
const GRAPH_H: f32 = 73.0;
/// Seconds of speed history kept per torrent, one sample per engine update.
const SAMPLES: usize = 60;
/// How often to look for links and files opened by another copy.
const REQUESTS_EVERY: Duration = Duration::from_millis(250);
/// Long enough for the running copy to finish starting or quitting.
const HAND_OVER_PATIENCE: Duration = Duration::from_secs(30);

pub fn run(rt: &tokio::runtime::Runtime, sources: Vec<String>) -> anyhow::Result<()> {
    let mut sources: Vec<String> = sources.iter().map(|s| engine::absolute_source(s)).collect();
    let dirs = directories::ProjectDirs::from("", "", "rust-torrent")
        .context("cannot determine a data folder for this user")?;
    let state_dir = dirs.data_dir().to_owned();
    let Some(instance) = Instance::claim(&state_dir)? else {
        if sources.is_empty() {
            sources = open_urls::launch_events();
        }
        if instance::hand_over(&state_dir, &sources, HAND_OVER_PATIENCE)? == HandOver::NobodyRunning {
            // A new process, because macOS allows only one event loop in each and
            // `launch_events` may have used it up.
            std::process::Command::new(std::env::current_exe()?).arg("gui").spawn()?;
        }
        return Ok(());
    };
    let instance = Arc::new(instance);
    let settings = Settings::load(&state_dir)?;

    let engine = rt.block_on(Engine::start(EngineConfig {
        download_dir: settings.download_dir.clone(),
        state_dir: Some(state_dir.clone()),
        discovery: true,
        peers: Vec::new(),
        listen_port: settings.listen_port,
        upnp: settings.upnp,
        limits: settings.limits(),
        seed: settings.seed,
    }))?;
    for source in &sources {
        engine.add(source, Some(settings.download_dir.clone()));
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("rusTorrent")
            .with_inner_size([760.0, 460.0])
            .with_min_inner_size([600.0, 300.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };

    open_urls::listen();
    let requests = rt.spawn(take_requests(instance.clone(), engine.clone(), state_dir.clone()));
    let updater = Updater::new(rt.handle().clone(), settings.check_updates);
    let app_updater = updater.clone();
    let app_engine = engine.clone();
    let app_state_dir = state_dir.clone();
    eframe::run_native(
        "rust-torrent",
        options,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            open_urls::attach(&cc.egui_ctx);
            #[cfg(any(target_os = "macos", windows))]
            open_urls::register_drops(cc);
            app_updater.start(cc.egui_ctx.clone());
            let inbox = Inbox::default();
            let ctx = cc.egui_ctx.clone();
            let sink = inbox.clone();
            app_engine.watch(Duration::from_secs(1), move |rows| {
                *sink.lock().unwrap() = Some(rows);
                ctx.request_repaint();
            });
            let rows = app_engine.snapshot();
            Ok(Box::new(App {
                selected: rows.first().map(|r| r.id),
                rows,
                engine: app_engine,
                inbox,
                filter: String::new(),
                add_link: None,
                inspector: Inspector { open: true, tab: Tab::Overview },
                details: None,
                history: History::default(),
                launched_with: (settings.listen_port, settings.upnp),
                settings,
                state_dir: app_state_dir,
                settings_open: false,
                login_error: None,
                confirm_remove: None,
                updater: app_updater,
                #[cfg(target_os = "linux")]
                _drops: open_urls::linux::register(cc),
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("GUI failed: {e}"))?;

    // From here on a copy started now waits for this one to quit and then runs itself.
    requests.abort();
    let _ = rt.block_on(requests);
    for source in open_urls::take() {
        engine.add(&source, saved_download_dir(&state_dir));
    }
    rt.block_on(engine.shutdown());
    drop(instance);
    updater.relaunch_if_installed();
    Ok(())
}

/// Runs apart from the UI, which some desktops stop drawing while its window is hidden.
async fn take_requests(instance: Arc<Instance>, engine: Engine, state_dir: PathBuf) {
    loop {
        let opened = instance.take_requests(|source| {
            engine.add(source, saved_download_dir(&state_dir));
        });
        if opened {
            open_urls::raise();
        }
        tokio::time::sleep(REQUESTS_EVERY).await;
    }
}

/// The folder chosen in the settings, for code that runs without the `App`.
fn saved_download_dir(state_dir: &Path) -> Option<PathBuf> {
    Settings::load(state_dir).ok().map(|s| s.download_dir)
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Overview,
    Files,
}

struct Inspector {
    open: bool,
    tab: Tab,
}

/// Everything that can be done to one torrent, from the toolbar, the row menu or the keyboard.
#[derive(Clone, Copy, PartialEq)]
enum Action {
    Pause,
    Resume,
    Retry,
    Stop,
    Reveal,
    CopyMagnet,
    Remove,
}

impl Action {
    /// What the first toolbar button and the space bar do for `row`.
    fn primary(row: &TorrentRow) -> Option<Action> {
        match (&row.state, row.id) {
            (TorrentState::Downloading | TorrentState::Seeding | TorrentState::Checking, _) => Some(Action::Pause),
            (TorrentState::Paused | TorrentState::Stopped, _) => Some(Action::Resume),
            // librqbit restarts an errored torrent on unpause. A failed add has nothing to restart.
            (TorrentState::Error(_), TorrentId::Managed(_)) => Some(Action::Retry),
            (TorrentState::Error(_), TorrentId::Adding(_)) | (TorrentState::Resolving, _) => None,
        }
    }

    fn allowed(self, row: &TorrentRow) -> bool {
        let managed = matches!(row.id, TorrentId::Managed(_));
        match self {
            Action::Pause | Action::Resume | Action::Retry => Action::primary(row) == Some(self),
            Action::Stop => {
                managed
                    && matches!(
                        row.state,
                        TorrentState::Downloading | TorrentState::Seeding | TorrentState::Checking | TorrentState::Paused
                    )
            }
            Action::Reveal | Action::CopyMagnet => managed,
            Action::Remove => true,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Action::Pause => "Pause",
            Action::Resume => "Resume",
            Action::Retry => "Retry",
            Action::Stop => "Stop",
            Action::Reveal if cfg!(target_os = "macos") => "Show in Finder",
            Action::Reveal => "Show in folder",
            Action::CopyMagnet => "Copy magnet link",
            Action::Remove => "Remove…",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Action::Pause => "Pause until you resume it or quit rusTorrent (Space)",
            Action::Resume => "Resume (Space)",
            Action::Retry => "Retry (Space)",
            Action::Stop => "Stop, and stay stopped after rusTorrent restarts",
            Action::Remove => "Remove (Delete)",
            other => other.label(),
        }
    }

    fn icon(self) -> Icon {
        match self {
            Action::Pause => Icon::Pause,
            Action::Resume => Icon::Play,
            Action::Retry => Icon::Retry,
            Action::Stop => Icon::Stop,
            Action::Reveal => Icon::Folder,
            Action::CopyMagnet => Icon::Copy,
            Action::Remove => Icon::Trash,
        }
    }
}

#[derive(Clone, Copy)]
enum Icon {
    Pause,
    Play,
    Retry,
    Stop,
    Folder,
    Copy,
    Trash,
    Gear,
    Plus,
    ArrowDown,
    ArrowUp,
    CaretDown,
    CaretUp,
    Search,
}

impl Icon {
    /// Codepoints in Phosphor regular.
    fn glyph(self) -> &'static str {
        match self {
            Icon::Pause => "\u{E39E}",
            Icon::Play => "\u{E3D0}",
            Icon::Retry => "\u{E036}",
            Icon::Stop => "\u{E46C}",
            Icon::Folder => "\u{E256}",
            Icon::Copy => "\u{E1CA}",
            Icon::Trash => "\u{E4A6}",
            Icon::Gear => "\u{E272}",
            Icon::Plus => "\u{E3D4}",
            Icon::ArrowDown => "\u{E03E}",
            Icon::ArrowUp => "\u{E08E}",
            Icon::CaretDown => "\u{E136}",
            Icon::CaretUp => "\u{E13C}",
            Icon::Search => "\u{E30C}",
        }
    }

    fn text(self, size: f32) -> RichText {
        RichText::new(self.glyph()).family(theme::icons()).size(size)
    }

    fn button(self, label: &str) -> egui::Button<'_> {
        egui::Button::new((self.text(14.0), label))
    }

    fn toolbar_button(self) -> egui::Button<'static> {
        egui::Button::new(self.text(16.0)).frame_when_inactive(false).min_size(vec2(TOOL_W, TOOL_H))
    }
}

struct App {
    engine: Engine,
    inbox: Inbox,
    rows: Vec<TorrentRow>,
    selected: Option<TorrentId>,
    filter: String,
    /// `Some` while the add dialog is open, holding what has been typed so far.
    add_link: Option<String>,
    inspector: Inspector,
    /// For `selected`, refreshed whenever the rows or the selection change.
    details: Option<(TorrentId, TorrentDetails)>,
    history: History,
    settings: Settings,
    state_dir: PathBuf,
    settings_open: bool,
    login_error: Option<String>,
    /// Port and UPnP the engine started with; changing them takes a restart.
    launched_with: (u16, bool),
    confirm_remove: Option<(TorrentId, String)>,
    updater: Updater,
    #[cfg(target_os = "linux")]
    _drops: Option<open_urls::linux::Drops>,
}

/// Down and up rates of each torrent over the last [`SAMPLES`] engine updates, oldest first.
#[derive(Default)]
struct History(HashMap<TorrentId, VecDeque<(u64, u64)>>);

impl History {
    fn record(&mut self, rows: &[TorrentRow]) {
        self.0.retain(|id, _| rows.iter().any(|r| r.id == *id));
        for row in rows {
            let samples = self.0.entry(row.id).or_default();
            if samples.len() == SAMPLES {
                samples.pop_front();
            }
            samples.push_back((row.down_bps, row.up_bps));
        }
    }

    fn of(&self, id: TorrentId) -> Vec<(u64, u64)> {
        self.0.get(&id).map(|s| s.iter().copied().collect()).unwrap_or_default()
    }
}

impl App {
    fn add(&mut self, source: &str) {
        let id = self.engine.add(source, Some(self.settings.download_dir.clone()));
        self.set_rows(self.engine.snapshot());
        self.selected = Some(id);
    }

    /// Keeps the selection on the same row position when its id disappears, which is what
    /// happens when a torrent finishes resolving and turns from `Adding` into `Managed`.
    fn set_rows(&mut self, rows: Vec<TorrentRow>) {
        let old_index = self.selected.and_then(|id| self.rows.iter().position(|r| r.id == id));
        if self.selected.is_none_or(|id| !rows.iter().any(|r| r.id == id)) {
            self.selected = match old_index {
                Some(i) if !rows.is_empty() => Some(rows[i.min(rows.len() - 1)].id),
                _ => rows.first().map(|r| r.id),
            };
        }
        self.rows = rows;
        self.details = None;
    }

    fn selected_row(&self) -> Option<&TorrentRow> {
        let id = self.selected?;
        self.rows.iter().find(|r| r.id == id)
    }

    fn selected_details(&mut self) -> Option<&TorrentDetails> {
        let id = self.selected?;
        if self.details.as_ref().is_none_or(|(for_id, _)| *for_id != id) {
            self.details = self.engine.details(id).map(|d| (id, d));
        }
        self.details.as_ref().map(|(_, d)| d)
    }

    fn visible(&self) -> Vec<usize> {
        let needle = self.filter.trim().to_lowercase();
        (0..self.rows.len())
            .filter(|&i| needle.is_empty() || self.rows[i].name.to_lowercase().contains(&needle))
            .collect()
    }

    fn run(&mut self, ctx: &egui::Context, action: Action, row: &TorrentRow) {
        if !action.allowed(row) {
            return;
        }
        match action {
            Action::Pause => self.engine.pause(row.id),
            Action::Resume | Action::Retry => self.engine.resume(row.id),
            Action::Stop => self.engine.stop(row.id),
            Action::Reveal => {
                if let Some(details) = self.engine.details(row.id) {
                    reveal(&details);
                }
            }
            Action::CopyMagnet => {
                if let Some(details) = self.engine.details(row.id) {
                    ctx.copy_text(magnet_link(&details.info_hash, &row.name));
                }
            }
            Action::Remove => self.confirm_remove = Some((row.id, row.name.clone())),
        }
    }

    /// Saves `settings` and applies whatever can change while running.
    fn apply(&mut self, settings: Settings) {
        if settings == self.settings {
            return;
        }
        settings.save(&self.state_dir);
        self.engine.set_seed(settings.seed);
        self.engine.set_limits(settings.limits());
        self.updater.set_enabled(settings.check_updates);
        self.settings = settings;
    }

    fn pick_download_dir(&mut self) {
        if let Some(dir) = rfd::FileDialog::new().set_directory(&self.settings.download_dir).pick_folder() {
            self.apply(Settings { download_dir: dir, ..self.settings.clone() });
        }
    }

    fn keyboard(&mut self, ui: &Ui) {
        if ui.input_mut(|i| i.consume_shortcut(&SETTINGS_SHORTCUT)) {
            self.settings_open = true;
        }
        if ui.memory(|m| m.focused().is_some())
            || self.add_link.is_some()
            || self.confirm_remove.is_some()
            || self.settings_open
        {
            return;
        }
        let (up, down, space, delete, pasted) = ui.input(|i| {
            let pasted = i.events.iter().find_map(|e| match e {
                egui::Event::Paste(text) => Some(text.trim().to_owned()),
                _ => None,
            });
            (
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::Space),
                i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                pasted,
            )
        });
        if let Some(text) = pasted
            && looks_like_source(&text)
        {
            self.add(&text);
            return;
        }
        if up || down {
            let visible = self.visible();
            let at = self
                .selected
                .and_then(|id| visible.iter().position(|&i| self.rows[i].id == id));
            let next = match (at, down) {
                (None, _) => 0,
                (Some(p), true) => (p + 1).min(visible.len().saturating_sub(1)),
                (Some(p), false) => p.saturating_sub(1),
            };
            if let Some(&i) = visible.get(next) {
                self.selected = Some(self.rows[i].id);
            }
        }
        if let Some(row) = self.selected_row().cloned() {
            if space && let Some(action) = Action::primary(&row) {
                self.run(ui.ctx(), action, &row);
            }
            if delete {
                self.run(ui.ctx(), Action::Remove, &row);
            }
        }
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let p = theme::palette(ui.visuals());
            let label = RichText::new("Add torrent").family(theme::semibold()).color(p.on_accent);
            let add = egui::Button::new((Icon::Plus.text(14.0).color(p.on_accent), label))
                .fill(p.accent)
                .stroke(Stroke::NONE)
                .min_size(vec2(0.0, TOOL_H));
            if ui.add(add).on_hover_text("Add a magnet link, URL or .torrent file").clicked() {
                self.add_link = Some(String::new());
            }
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);

            let row = self.selected_row().cloned();
            let primary = row.as_ref().and_then(Action::primary).unwrap_or(Action::Pause);
            for action in [primary, Action::Stop, Action::Reveal, Action::Remove] {
                let allowed = row.as_ref().is_some_and(|r| action.allowed(r));
                let button = ui
                    .add_enabled(allowed, action.icon().toolbar_button())
                    .on_hover_text(action.hint())
                    .on_disabled_hover_text(action.hint());
                if button.clicked()
                    && let Some(row) = &row
                {
                    self.run(ui.ctx(), action, row);
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let hint = format!("Settings ({})", ui.ctx().format_shortcut(&SETTINGS_SHORTCUT));
                if ui.add(Icon::Gear.toolbar_button()).on_hover_text(hint).clicked() {
                    self.settings_open = true;
                }
                ui.add_space(4.0);
                let width = (ui.available_width() * 0.3).clamp(150.0, 240.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter)
                        .prefix(Icon::Search.text(13.0).weak())
                        .hint_text("Filter torrents")
                        .margin(vec2(8.0, 4.0))
                        .min_size(vec2(0.0, TOOL_H))
                        .desired_width(width),
                );
            });
        });
    }

    fn table(&mut self, ui: &mut Ui) {
        let visible = self.visible();
        if self.rows.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.weak("Click + Add, paste a magnet link, or drop a torrent link or file here.");
            });
            return;
        }

        ui.spacing_mut().item_spacing.y = 0.0;
        let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEAD_H), Sense::hover());
        let weak = ui.visuals().weak_text_color();
        let small = FontId::proportional(12.0);
        let [name, progress, down, up, eta] = columns(head);
        let p = ui.painter();
        text(p, name, "Name", &small, weak, Align2::LEFT_CENTER);
        text(p, progress, "Progress", &small, weak, Align2::LEFT_CENTER);
        text(p, down, "Download", &small, weak, Align2::RIGHT_CENTER);
        text(p, up, "Upload", &small, weak, Align2::RIGHT_CENTER);
        text(p, eta, "ETA", &small, weak, Align2::RIGHT_CENTER);
        rule(ui, head, theme::palette(ui.visuals()).line);

        let mut reveal_selected = false;
        let mut chosen: Option<(Action, TorrentRow)> = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for &i in &visible {
                let row = &self.rows[i];
                let selected = self.selected == Some(row.id);
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
                paint_row(ui, rect, row, selected, resp.hovered());
                if resp.clicked() || resp.secondary_clicked() {
                    self.selected = Some(row.id);
                }
                resp.context_menu(|ui| {
                    if let Some(action) = row_menu(ui, row) {
                        chosen = Some((action, row.clone()));
                    }
                });
                if resp.double_clicked() {
                    if row.total_bytes > 0 && row.done_bytes == row.total_bytes {
                        reveal_selected = true;
                    } else {
                        self.inspector.open = true;
                    }
                }
            }
            if visible.is_empty() {
                ui.add_space(12.0);
                ui.vertical_centered(|ui| ui.weak("No torrent matches the filter."));
            }
        });
        if reveal_selected && let Some(details) = self.selected_details() {
            reveal(details);
        }
        if let Some((action, row)) = chosen {
            self.run(ui.ctx(), action, &row);
        }
    }

    fn inspector_header(&mut self, ui: &mut Ui) {
        let summary = self
            .selected_row()
            .map(|row| format!("{}  ·  {} {}", row.state.label(), row.peers, plural(row.peers, "peer")));
        bar(ui, TABS_H, |ui| {
            ui.spacing_mut().item_spacing.x = 20.0;
            let p = theme::palette(ui.visuals());
            for (tab, label) in [(Tab::Overview, "Overview"), (Tab::Files, "Files")] {
                let current = self.inspector.open && self.inspector.tab == tab;
                let color = if current { p.accent } else { p.muted };
                let button = egui::Button::new(RichText::new(label).color(color)).frame(false).min_size(vec2(0.0, TABS_H));
                let resp = ui.add(button);
                if current {
                    ui.painter().hline(resp.rect.x_range(), resp.rect.bottom() - 1.0, Stroke::new(2.0, p.accent));
                }
                if resp.clicked() {
                    self.inspector = Inspector { open: true, tab };
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let caret = if self.inspector.open { Icon::CaretDown } else { Icon::CaretUp };
                if ui
                    .add(egui::Button::new(caret.text(14.0).weak()).frame_when_inactive(false).min_size(vec2(24.0, 24.0)))
                    .on_hover_text(if self.inspector.open { "Hide details" } else { "Show details" })
                    .clicked()
                {
                    self.inspector.open = !self.inspector.open;
                }
                if let Some(summary) = summary {
                    ui.add(egui::Label::new(RichText::new(summary).size(12.0).weak()).truncate());
                }
            });
        });
    }

    fn inspector_body(&mut self, ui: &mut Ui) {
        let Some(row) = self.selected_row().cloned() else {
            ui.weak("Select a torrent to see its details.");
            return;
        };
        let tab = self.inspector.tab;
        let details = self.selected_details().cloned();
        let history = self.history.of(row.id);
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match tab {
            Tab::Overview => overview(ui, &row, details.as_ref(), &history),
            Tab::Files => files(ui, details.as_ref()),
        });
    }

    fn status(&mut self, ui: &mut Ui) {
        let (down, up) = self
            .rows
            .iter()
            .fold((0, 0), |(d, u), r| (d + r.down_bps, u + r.up_bps));
        bar(ui, STATUS_H, |ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            let p = theme::palette(ui.visuals());
            rate(ui, Icon::ArrowDown, down, p.accent);
            rate(ui, Icon::ArrowUp, up, p.ok);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let n = self.rows.len();
                ui.label(RichText::new(format!("{n} {}", plural(n as u32, "torrent"))).size(12.0));
                let path = tilde(&self.settings.download_dir);
                let width = ui.available_width() - ui.spacing().item_spacing.x - 2.0 * ui.spacing().button_padding.x;
                let text = fit_path(ui, &path, 12.0, width);
                let folder = egui::Button::new(RichText::new(text).size(12.0).weak()).frame(false).truncate();
                if ui.add(folder).on_hover_text(format!("{path}\nClick to change the download folder")).clicked() {
                    self.pick_download_dir();
                }
            });
        });
    }

    fn update_bar(&mut self, ui: &mut Ui, state: update::State) {
        use update::State;
        let (State::Available(release) | State::Installing(release) | State::Failed(release, _)) = &state else {
            return;
        };
        bar(ui, STATUS_H + 4.0, |ui| {
            let p = theme::palette(ui.visuals());
            // Buttons go first so a long error message cannot push them out of the window.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !matches!(state, State::Installing(_)) {
                    if ui.button("Later").clicked() {
                        self.updater.dismiss();
                    }
                    if self.updater.can_install() {
                        let label = if matches!(state, State::Failed(..)) { "Try again" } else { "Update and restart" };
                        let button = egui::Button::new(RichText::new(label).color(p.on_accent)).fill(p.accent);
                        if ui.add(button).on_hover_text("Torrents pick up where they left off").clicked() {
                            self.updater.install();
                        }
                        if ui.link("What's new").clicked() {
                            update::open_page(&release.page);
                        }
                    } else {
                        let button = egui::Button::new(RichText::new("Download").color(p.on_accent)).fill(p.accent);
                        if ui.add(button).clicked() {
                            update::open_page(&release.page);
                        }
                    }
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| match &state {
                    State::Available(r) => {
                        ui.add(egui::Label::new(format!("rusTorrent {} is available.", r.version)).truncate());
                    }
                    State::Installing(r) => {
                        ui.spinner();
                        ui.add(egui::Label::new(format!("Updating to {}…", r.version)).truncate());
                    }
                    State::Failed(r, e) => {
                        let text = RichText::new(format!("Could not update to {}: {e}", r.version)).color(p.err);
                        ui.add(egui::Label::new(text).truncate()).on_hover_text(e);
                    }
                    State::Current | State::Installed => {}
                });
            });
        });
    }

    fn add_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut link) = self.add_link.take() else { return };
        let mut keep_open = true;
        let modal = egui::Modal::new(egui::Id::unique("add_torrent")).frame(theme::dialog(ctx)).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Add torrent");
            ui.add_space(8.0);
            let edit = ui.add(
                egui::TextEdit::singleline(&mut link)
                    .hint_text("Magnet link or .torrent URL")
                    .desired_width(f32::INFINITY),
            );
            if !edit.has_focus() && link.is_empty() {
                edit.request_focus();
            }
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let can_add = !link.trim().is_empty();
                if (ui.add_enabled(can_add, egui::Button::new("Add")).clicked() || enter) && can_add {
                    self.add(link.trim());
                    keep_open = false;
                }
                if ui.button("Open .torrent…").clicked() {
                    if let Some(files) = rfd::FileDialog::new().add_filter("Torrent", &["torrent"]).pick_files() {
                        for f in files {
                            self.add(&f.to_string_lossy());
                        }
                    }
                    keep_open = false;
                }
                if ui.button("Cancel").clicked() {
                    keep_open = false;
                }
            });
        });
        if keep_open && !modal.should_close() {
            self.add_link = Some(link);
        }
    }

    fn settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let mut edited = self.settings.clone();
        let mut pick_folder = false;
        let modal = egui::Modal::new(egui::Id::unique("settings")).frame(theme::dialog(ctx)).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.heading("Settings");
            ui.add_space(10.0);
            egui::Grid::new("settings_grid")
                .num_columns(2)
                .spacing(vec2(16.0, 10.0))
                .show(ui, |ui| {
                    ui.weak("Download to");
                    ui.horizontal(|ui| {
                        let path = tilde(&edited.download_dir);
                        let button = text_width(ui, "Change…", egui::TextStyle::Button.resolve(ui.style()).size);
                        let width = ui.available_width() - button - 2.0 * ui.spacing().button_padding.x - ui.spacing().item_spacing.x;
                        let text = fit_path(ui, &path, egui::TextStyle::Body.resolve(ui.style()).size, width);
                        ui.add(egui::Label::new(text).truncate()).on_hover_text(&path);
                        pick_folder = ui.button("Change…").clicked();
                    });
                    ui.end_row();

                    ui.weak("When done");
                    ui.checkbox(&mut edited.seed, "Keep seeding to other peers");
                    ui.end_row();

                    ui.weak("At login");
                    let mut at_login = autostart::enabled();
                    if ui.checkbox(&mut at_login, "Open rusTorrent when you log in").changed() {
                        self.login_error = autostart::set(at_login).err().map(|e| format!("{e:#}"));
                    }
                    ui.end_row();

                    ui.weak("Download limit");
                    limit_editor(ui, &mut edited.down_limit);
                    ui.end_row();

                    ui.weak("Upload limit");
                    limit_editor(ui, &mut edited.up_limit);
                    ui.end_row();

                    ui.weak("Port");
                    ui.horizontal(|ui| {
                        let mut fixed = edited.listen_port != 0;
                        if ui.checkbox(&mut fixed, "Fixed").changed() {
                            edited.listen_port = if fixed { self.engine.listen_port().unwrap_or(51413) } else { 0 };
                        }
                        if fixed {
                            ui.add(egui::DragValue::new(&mut edited.listen_port).range(1024..=65535));
                        }
                        if let Some(port) = self.engine.listen_port() {
                            ui.weak(format!("listening on {port}"));
                        }
                    });
                    ui.end_row();

                    ui.label("");
                    ui.checkbox(&mut edited.upnp, "Forward the port on the router (UPnP)");
                    ui.end_row();

                    ui.weak("Updates");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut edited.check_updates, "Check for new versions");
                        ui.weak(concat!("you have ", env!("CARGO_PKG_VERSION")));
                    });
                    ui.end_row();
                });
            if let Some(e) = &self.login_error {
                ui.add_space(6.0);
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            if (edited.listen_port, edited.upnp) != self.launched_with {
                ui.add_space(6.0);
                ui.weak("Port changes apply the next time rusTorrent starts.");
            }
            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Done").clicked() {
                    self.settings_open = false;
                }
            });
        });
        if modal.should_close() {
            self.settings_open = false;
        }
        self.apply(edited);
        if pick_folder {
            self.pick_download_dir();
        }
    }

    fn remove_dialog(&mut self, ctx: &egui::Context) {
        let Some((id, name)) = self.confirm_remove.clone() else {
            return;
        };
        let modal = egui::Modal::new(egui::Id::unique("confirm_remove")).frame(theme::dialog(ctx)).show(ctx, |ui| {
            ui.set_max_width(360.0);
            ui.label(format!("Remove \"{name}\"?"));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Remove").clicked() {
                    self.engine.remove(id, false);
                    self.confirm_remove = None;
                }
                if ui.button("Remove and delete files").clicked() {
                    self.engine.remove(id, true);
                    self.confirm_remove = None;
                }
                if ui.button("Cancel").clicked() {
                    self.confirm_remove = None;
                }
            });
        });
        if modal.should_close() {
            self.confirm_remove = None;
        }
    }
}

impl eframe::App for App {
    /// Unlike `ui`, this also runs while the window is minimized.
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let opened = open_urls::take();
        if opened.is_empty() {
            return;
        }
        for source in opened {
            self.add(&source);
        }
        open_urls::raise();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let fresh = self.inbox.lock().unwrap().take();
        if let Some(rows) = fresh {
            self.history.record(&rows);
            self.set_rows(rows);
        }

        let dropped: Vec<PathBuf> = ui.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_owned())
                .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("torrent")))
                .collect()
        });
        for path in dropped {
            self.add(&path.to_string_lossy());
        }
        self.keyboard(ui);

        let p = theme::palette(ui.visuals());
        egui::Panel::top("toolbar")
            .frame(egui::Frame::new().fill(p.pane).inner_margin(egui::Margin::symmetric(13, 6)))
            .show(ui, |ui| self.toolbar(ui));

        let update = self.updater.state();
        if update == update::State::Installed {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        } else if update != update::State::Current {
            egui::Panel::top("update")
                .frame(egui::Frame::new().fill(p.sel).inner_margin(egui::Margin::symmetric(13, 0)))
                .show(ui, |ui| self.update_bar(ui, update));
        }

        egui::Panel::bottom("status")
            .frame(egui::Frame::new().fill(p.pane).inner_margin(egui::Margin::symmetric(13, 0)))
            .show(ui, |ui| self.status(ui));

        egui::Panel::bottom("inspector")
            .resizable(false)
            .frame(egui::Frame::new().fill(p.inset))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(13, 0))
                    .show(ui, |ui| self.inspector_header(ui));
                if self.inspector.open {
                    let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                    ui.painter().rect_filled(line, CornerRadius::ZERO, p.line);
                    ui.allocate_ui(vec2(ui.available_width(), INSPECTOR_BODY_H), |ui| {
                        ui.set_min_height(INSPECTOR_BODY_H);
                        ui.spacing_mut().item_spacing.y = 6.0;
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(13, 10))
                            .show(ui, |ui| self.inspector_body(ui));
                    });
                }
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.win))
            .show(ui, |ui| self.table(ui));

        self.add_dialog(ui.ctx());
        self.remove_dialog(ui.ctx());
        self.settings_dialog(ui.ctx());
    }
}

fn overview(ui: &mut Ui, row: &TorrentRow, details: Option<&TorrentDetails>, history: &[(u64, u64)]) {
    ui.spacing_mut().item_spacing.x = 28.0;
    ui.columns(2, |cols| {
        for col in cols.iter_mut() {
            col.spacing_mut().item_spacing.x = 8.0;
        }
        facts(&mut cols[0], row, details);
        speeds(&mut cols[1], row, history);
    });
}

fn facts(ui: &mut Ui, row: &TorrentRow, details: Option<&TorrentDetails>) {
    let p = theme::palette(ui.visuals());
    if let TorrentState::Error(e) = &row.state {
        ui.add(egui::Label::new(RichText::new(e).color(p.err)).wrap());
    }
    let size = if row.total_bytes == 0 {
        "-".to_owned()
    } else {
        format!("{} of {}", Bytes(row.done_bytes), Bytes(row.total_bytes))
    };
    let folder = details.map_or("-".to_owned(), |d| tilde(&d.folder));
    let hash = details.map_or("-", |d| d.info_hash.as_str());
    let value_w = (ui.available_width() - KEY_W - 8.0).max(40.0);
    ui.spacing_mut().interact_size.y = 16.0;
    egui::Grid::new("facts")
        .num_columns(2)
        .min_col_width(KEY_W)
        .spacing(vec2(8.0, 5.0))
        .show(ui, |ui| {
            for (key, value) in [
                ("Status", RichText::new(row.state.label()).color(state_color(&row.state, p))),
                ("Downloaded", RichText::new(size)),
                ("Time left", RichText::new(Eta(row.eta).to_string())),
                ("Saved in", RichText::new(folder)),
                ("Info hash", RichText::new(hash).monospace().size(11.0)),
            ] {
                ui.weak(key);
                ui.scope(|ui| {
                    ui.set_width(value_w);
                    ui.add(egui::Label::new(value).truncate());
                });
                ui.end_row();
            }
        });
}

/// Current rates over a graph of the last [`SAMPLES`] seconds.
fn speeds(ui: &mut Ui, row: &TorrentRow, history: &[(u64, u64)]) {
    let p = theme::palette(ui.visuals());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 16.0;
        rate(ui, Icon::ArrowDown, row.down_bps, p.accent);
        rate(ui, Icon::ArrowUp, row.up_bps, p.ok);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new("Last 60s").small().weak())
        });
    });
    ui.add_space(2.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), GRAPH_H), Sense::hover());
    let painter = ui.painter_at(rect.expand(1.0));
    for i in 0..4 {
        let y = rect.top() + 0.5 + i as f32 * (rect.height() - 1.0) / 3.0;
        let line = [pos2(rect.left(), y), pos2(rect.right(), y)];
        painter.extend(egui::Shape::dashed_line(&line, Stroke::new(1.0, p.line), 3.0, 4.0));
    }
    if history.len() < 2 {
        return;
    }
    let peak = history.iter().map(|&(d, u)| d.max(u)).max().unwrap_or(0).max(1) as f32;
    let step = rect.width() / (SAMPLES - 1) as f32;
    let newest = history.len() - 1;
    for (pick, color) in [(0, p.accent), (1, p.ok)] {
        let points: Vec<_> = history
            .iter()
            .enumerate()
            .map(|(i, &(d, u))| {
                let v = if pick == 0 { d } else { u } as f32;
                pos2(rect.right() - (newest - i) as f32 * step, rect.bottom() - 1.0 - v / peak * (rect.height() - 6.0))
            })
            .collect();
        let mut area = egui::Mesh::default();
        let fill = color.gamma_multiply(0.14);
        for (i, &pt) in points.iter().enumerate() {
            area.colored_vertex(pt, fill);
            area.colored_vertex(pos2(pt.x, rect.bottom()), fill);
            if i > 0 {
                let b = 2 * i as u32;
                area.add_triangle(b - 2, b - 1, b);
                area.add_triangle(b - 1, b + 1, b);
            }
        }
        painter.add(area);
        painter.line(points, Stroke::new(1.5, color));
    }
}

fn files(ui: &mut Ui, details: Option<&TorrentDetails>) {
    let Some(files) = details.map(|d| &d.files).filter(|f| !f.is_empty()) else {
        ui.weak("The file list appears once the torrent's metadata has been fetched.");
        return;
    };
    for f in files {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
        let pct = (f.done * 100).checked_div(f.len).unwrap_or(100);
        let font = FontId::proportional(12.5);
        let weak = ui.visuals().weak_text_color();
        let p = ui.painter();
        let path = rect.with_max_x(rect.right() - 140.0);
        let size = Rect::from_x_y_ranges(rect.right() - 136.0..=rect.right() - 50.0, rect.y_range());
        let done = Rect::from_x_y_ranges(rect.right() - 46.0..=rect.right(), rect.y_range());
        text(p, path, &f.path.display().to_string(), &font, ui.visuals().text_color(), Align2::LEFT_CENTER);
        text(p, size, &Bytes(f.len).to_string(), &font, weak, Align2::RIGHT_CENTER);
        text(p, done, &format!("{pct}%"), &font, weak, Align2::RIGHT_CENTER);
        rule(ui, rect, theme::palette(ui.visuals()).hairline);
    }
}

fn paint_row(ui: &Ui, rect: Rect, row: &TorrentRow, selected: bool, hovered: bool) {
    let palette = theme::palette(ui.visuals());
    let p = ui.painter();
    if selected {
        p.rect_filled(rect, CornerRadius::ZERO, palette.sel);
        p.rect_filled(rect.with_max_x(rect.left() + 3.0), CornerRadius::ZERO, palette.accent);
    } else if hovered {
        p.rect_filled(rect, CornerRadius::ZERO, palette.pane);
    }
    rule(ui, rect, palette.hairline);

    let [name, progress, down, up, eta] = columns(rect);
    let color = state_color(&row.state, palette);
    state_icon(p, pos2(name.left() + 8.0, name.center().y), &row.state, color);

    let font = FontId::proportional(13.0);
    text(p, name.with_min_x(name.left() + 24.0), &row.name, &font, palette.text, Align2::LEFT_CENTER);

    let track = Rect::from_min_size(
        pos2(progress.left(), progress.center().y - 2.0),
        vec2(progress.width() - 44.0, 4.0),
    );
    p.rect_filled(track, CornerRadius::same(2), palette.track);
    if row.total_bytes > 0 {
        let fill = track.with_max_x(track.left() + track.width() * row.fraction());
        p.rect_filled(fill, CornerRadius::same(2), color);
        let pct = format!("{:.0}%", row.fraction() * 100.0);
        let small = FontId::proportional(12.0);
        text(p, progress.with_min_x(track.right()), &pct, &small, palette.muted, Align2::RIGHT_CENTER);
    }

    let value = |rect: Rect, s: String| {
        let color = if s == "-" { palette.muted } else { palette.text };
        text(p, rect, &s, &font, color, Align2::RIGHT_CENTER);
    };
    let speed = |bps: u64| if bps == 0 { "-".to_owned() } else { format!("{}/s", Bytes(bps)) };
    value(down, speed(row.down_bps));
    value(up, speed(row.up_bps));
    value(eta, Eta(row.eta).to_string());
}

/// A ring in the state's color with a glyph for the state inside.
fn state_icon(p: &egui::Painter, c: egui::Pos2, state: &TorrentState, color: Color32) {
    let stroke = Stroke::new(1.4, color);
    p.circle_stroke(c, 7.0, stroke);
    let at = |x: f32, y: f32| pos2(c.x + x, c.y + y);
    match state {
        TorrentState::Downloading => {
            p.line_segment([at(0.0, -3.5), at(0.0, 3.0)], stroke);
            p.line(vec![at(-3.0, 0.2), at(0.0, 3.2), at(3.0, 0.2)], stroke);
        }
        TorrentState::Seeding => {
            p.line_segment([at(0.0, 3.5), at(0.0, -3.0)], stroke);
            p.line(vec![at(-3.0, -0.2), at(0.0, -3.2), at(3.0, -0.2)], stroke);
        }
        TorrentState::Paused => {
            p.line_segment([at(-1.8, -3.0), at(-1.8, 3.0)], stroke);
            p.line_segment([at(1.8, -3.0), at(1.8, 3.0)], stroke);
        }
        TorrentState::Stopped => {
            p.rect_filled(Rect::from_center_size(c, vec2(5.5, 5.5)), CornerRadius::same(1), color);
        }
        TorrentState::Checking => {
            for x in [-3.0, 0.0, 3.0] {
                p.circle_filled(at(x, 0.0), 1.0, color);
            }
        }
        TorrentState::Error(_) => {
            p.line_segment([at(0.0, -3.5), at(0.0, 0.8)], stroke);
            p.circle_filled(at(0.0, 3.2), 1.0, color);
        }
        TorrentState::Resolving => {}
    }
}

fn columns(rect: Rect) -> [Rect; 5] {
    let inner = rect.shrink2(vec2(PAD, 0.0));
    let fixed: f32 = COLS.iter().sum::<f32>() + GAP * COLS.len() as f32;
    let name = inner.with_max_x(inner.right() - fixed);
    let mut x = name.right() + GAP;
    let mut out = [name; 5];
    for (slot, w) in out[1..].iter_mut().zip(COLS) {
        *slot = Rect::from_x_y_ranges(x..=x + w, inner.y_range());
        x += w + GAP;
    }
    out
}

/// One line of text in `rect`, cut with an ellipsis when it does not fit.
fn text(p: &egui::Painter, rect: Rect, s: &str, font: &FontId, color: Color32, align: Align2) {
    let mut job = LayoutJob::single_section(s.to_owned(), TextFormat::simple(font.clone(), color));
    job.wrap = TextWrapping::truncate_at_width(rect.width().max(0.0));
    let galley = p.layout_job(job);
    let pos = align.align_size_within_rect(galley.size(), rect).min;
    p.galley(pos, galley, color);
}

fn rule(ui: &Ui, rect: Rect, color: Color32) {
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, color));
}

/// A full-width row of fixed height with its contents centered vertically.
fn bar(ui: &mut Ui, height: f32, add_contents: impl FnOnce(&mut Ui)) {
    let layout = egui::Layout::left_to_right(egui::Align::Center);
    ui.allocate_ui_with_layout(vec2(ui.available_width(), height), layout, |ui| {
        ui.set_min_height(height);
        add_contents(ui);
    });
}

fn state_color(state: &TorrentState, p: &Palette) -> Color32 {
    match state {
        TorrentState::Downloading => p.accent,
        TorrentState::Seeding => p.ok,
        TorrentState::Checking => p.warn,
        TorrentState::Error(_) => p.err,
        TorrentState::Paused | TorrentState::Stopped | TorrentState::Resolving => p.muted,
    }
}

/// Opens the torrent in the system file manager: a single file is shown selected in its folder,
/// a multi-file torrent opens its own folder.
fn reveal(details: &TorrentDetails) {
    let target = match details.files.as_slice() {
        [only] => details.folder.join(&only.path),
        _ => details.folder.clone(),
    };
    let target = if target.exists() { target } else { details.folder.clone() };
    #[cfg(target_os = "macos")]
    let result = if target.is_dir() {
        std::process::Command::new("open").arg(&target).spawn()
    } else {
        std::process::Command::new("open").arg("-R").arg(&target).spawn()
    };
    #[cfg(target_os = "windows")]
    let result = if target.is_dir() {
        std::process::Command::new("explorer").arg(&target).spawn()
    } else {
        std::process::Command::new("explorer").arg(format!("/select,{}", target.display())).spawn()
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let result = std::process::Command::new("xdg-open")
        .arg(if target.is_dir() { &target } else { &details.folder })
        .spawn();
    if let Err(e) = result {
        eprintln!("revealing {}: {e}", target.display());
    }
}

fn row_menu(ui: &mut Ui, row: &TorrentRow) -> Option<Action> {
    let mut chosen = None;
    let primary = Action::primary(row).unwrap_or(Action::Pause);
    let items = [Some(primary), Some(Action::Stop), None, Some(Action::Reveal), Some(Action::CopyMagnet), None, Some(Action::Remove)];
    for item in items {
        let Some(action) = item else {
            ui.separator();
            continue;
        };
        if ui.add_enabled(action.allowed(row), action.icon().button(action.label())).clicked() {
            chosen = Some(action);
            ui.close();
        }
    }
    chosen
}

/// Trackers are not kept, so the link relies on DHT to find peers.
fn magnet_link(info_hash: &str, name: &str) -> String {
    let mut dn = String::new();
    for b in name.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => dn.push(b as char),
            _ => dn.push_str(&format!("%{b:02X}")),
        }
    }
    format!("magnet:?xt=urn:btih:{info_hash}&dn={dn}")
}

const SETTINGS_SHORTCUT: egui::KeyboardShortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, Key::Comma);

fn limit_editor(ui: &mut Ui, limit: &mut settings::Limit) {
    ui.horizontal(|ui| {
        ui.checkbox(&mut limit.on, "");
        ui.add_enabled(
            limit.on,
            egui::DragValue::new(&mut limit.kib_per_s).range(1..=1_000_000).suffix(" KB/s").speed(10.0),
        );
        if !limit.on {
            ui.weak("unlimited");
        }
    });
}

fn looks_like_source(text: &str) -> bool {
    text.starts_with("magnet:")
        || ((text.starts_with("http://") || text.starts_with("https://")) && text.ends_with(".torrent"))
}

fn tilde(path: &Path) -> String {
    match directories::UserDirs::new().and_then(|u| path.strip_prefix(u.home_dir()).ok().map(Path::to_owned)) {
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

/// Shortens a path from the front so it fits in `width`, keeping the folders nearest the
/// end, which tell paths apart: `…/Media/Films/2024` instead of `~/Media/Fil…`.
fn fit_path(ui: &Ui, path: &str, size: f32, width: f32) -> String {
    let sep = std::path::MAIN_SEPARATOR_STR;
    let parts: Vec<&str> = path.split(sep).collect();
    std::iter::once(path.to_owned())
        .chain((1..parts.len()).map(|start| format!("…{sep}{}", parts[start..].join(sep))))
        .find(|text| text_width(ui, text, size) <= width)
        .unwrap_or_else(|| format!("…{sep}{}", parts.last().unwrap_or(&"")))
}

fn text_width(ui: &Ui, text: &str, size: f32) -> f32 {
    ui.painter().layout_no_wrap(text.to_owned(), egui::FontId::proportional(size), Color32::WHITE).size().x
}

fn rate(ui: &mut Ui, arrow: Icon, bps: u64, color: Color32) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(arrow.text(12.0).color(color));
        ui.label(RichText::new(format!("{}/s", Bytes(bps))).size(12.0).color(color));
    });
}

fn plural(n: u32, word: &str) -> String {
    if n == 1 { word.to_owned() } else { format!("{word}s") }
}
