#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod folder_picker;
mod s3_config;
mod theme;
mod widgets;

use std::{
    cell::Cell,
    collections::VecDeque,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use aws_credential_types::Credentials;
use eframe::egui;
use network_repacker::{
    DEFAULT_BLOCK_SIZE,
    transport::{
        EXPORT_STATE_DIRECTORY, RestoreControl, RestorePreparation, RestoreState, S3Upload,
        restore_https_with_phases, verify_public_access,
    },
};
use s3_config::S3Connection;
use serde::{Deserialize, Serialize};
use theme::{ThemeChoice, icon, palette, semibold, size};
use widgets::{Kind, Severity, StepState, button, caption, card, card_title, info_bar};

#[derive(Default, PartialEq)]
enum Page {
    #[default]
    Export,
    Restore,
    Transfers,
    Connections,
}

#[derive(Clone, Copy, PartialEq)]
enum TransferKind {
    Export,
    Restore,
}

impl TransferKind {
    fn steps(self) -> &'static [&'static str] {
        match self {
            Self::Export => &["Indexation", "Envoi", "Vérification du lien"],
            Self::Restore => &[
                "Manifeste",
                "Préparation",
                "Reprise",
                "Transfert",
                "Publication",
            ],
        }
    }
}

const SAMPLE_CAPACITY: usize = 60;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    source: String,
    prefix: String,
    manifest_url: String,
    destination: String,
    theme: ThemeChoice,
}

enum Event {
    Status(String),
    Indexing(usize, u64),
    Preparation(String, Option<(usize, usize, &'static str)>, usize),
    Progress {
        message: &'static str,
        done: usize,
        total: usize,
        written: Option<u64>,
        useful: u64,
        wire: u64,
        at: Instant,
    },
    TransferFinished(Instant),
    Exported {
        key: String,
        url: String,
        access_error: Option<String>,
        cleanup_warning: Option<String>,
    },
    Restored(Option<String>),
    RestoreCancelled,
    Error(String),
}

struct TransferMean {
    started: Instant,
    finished: Option<Instant>,
    pause_started: Option<Instant>,
    paused: Duration,
    useful: u64,
    wire: u64,
}

impl TransferMean {
    fn new(started: Instant) -> Self {
        Self {
            started,
            finished: None,
            pause_started: None,
            paused: Duration::ZERO,
            useful: 0,
            wire: 0,
        }
    }

    fn set_paused(&mut self, paused: bool, at: Instant) {
        if self.finished.is_some() {
            return;
        }
        if paused {
            self.pause_started.get_or_insert(at);
        } else if let Some(start) = self.pause_started.take() {
            self.paused += at.saturating_duration_since(start);
        }
    }

    fn finish(&mut self, at: Instant) {
        if self.finished.is_none() {
            self.set_paused(false, at);
            self.finished = Some(at);
        }
    }

    fn elapsed(&self, now: Instant) -> Duration {
        self.finished
            .or(self.pause_started)
            .unwrap_or(now)
            .saturating_duration_since(self.started)
            .saturating_sub(self.paused)
    }
}

struct App {
    page: Page,
    config_path: Option<PathBuf>,
    config_snapshot: Option<Vec<u8>>,
    config_blocked: bool,
    config_status: Option<String>,
    settings: Settings,
    connections: Vec<S3Connection>,
    selected_connection: Option<usize>,
    connection_draft: Option<(Option<usize>, S3Connection)>,
    confirm_delete_connection: Option<usize>,
    connection_error: Option<String>,
    receiver: Option<Receiver<Event>>,
    message: String,
    progress: Option<(usize, usize, &'static str)>,
    indexed: Option<(usize, u64)>,
    restore_written: Option<u64>,
    mean: Option<TransferMean>,
    restore_control: Option<Arc<RestoreControl>>,
    confirm_restore_cancel: bool,
    link: Option<(String, bool)>,
    page_since: Instant,
    toasts: widgets::Toasts,
    kind: Option<TransferKind>,
    step: usize,
    outcome: Option<(Severity, &'static str)>,
    done_start: Option<usize>,
    samples: VecDeque<f32>,
    last_sample: Option<(Instant, u64)>,
    copied_at: Option<Instant>,
}

impl App {
    fn new(path: io::Result<PathBuf>) -> Self {
        let mut config_status = None;
        let config_path = path
            .map_err(|error| {
                config_status = Some(format!(
                    "Emplacement de la configuration indisponible : {error}"
                ));
            })
            .ok();
        let mut config_blocked = false;
        let (settings, connections, selected_connection, config_snapshot) = match config_path
            .as_deref()
            .map(s3_config::load)
        {
            Some(Ok(Some(loaded))) => (
                loaded.settings,
                loaded.connections,
                loaded.selected,
                Some(loaded.snapshot),
            ),
            Some(Err(error)) => {
                config_blocked = true;
                config_status = Some(format!(
                    "Configuration illisible, fichier conservé : {error}. La saisie en mémoire reste disponible."
                ));
                (Settings::default(), Vec::new(), None, None)
            }
            _ => (Settings::default(), Vec::new(), None, None),
        };
        Self {
            page: Page::default(),
            config_path,
            config_snapshot,
            config_blocked,
            config_status,
            settings,
            connections,
            selected_connection,
            connection_draft: None,
            confirm_delete_connection: None,
            connection_error: None,
            receiver: None,
            message: String::new(),
            progress: None,
            indexed: None,
            restore_written: None,
            mean: None,
            restore_control: None,
            confirm_restore_cancel: false,
            link: None,
            page_since: Instant::now(),
            toasts: widgets::Toasts::default(),
            kind: None,
            step: 0,
            outcome: None,
            done_start: None,
            samples: VecDeque::with_capacity(SAMPLE_CAPACITY),
            last_sample: None,
            copied_at: None,
        }
        .with_startup_notice()
    }

    fn with_startup_notice(mut self) -> Self {
        if let Some(status) = &self.config_status {
            self.toasts.push(Severity::Warning, status.clone());
        }
        self
    }

    fn go(&mut self, page: Page) {
        if self.page != page {
            self.page = page;
            self.page_since = Instant::now();
        }
    }

    fn save_configuration(&mut self) {
        let Some(path) = self.config_path.as_deref() else {
            return;
        };
        if self.config_blocked {
            return;
        }
        match s3_config::save(
            path,
            &self.settings,
            &self.connections,
            self.selected_connection,
            self.config_snapshot.as_deref(),
        ) {
            Ok(bytes) => {
                self.config_snapshot = Some(bytes);
                self.toasts.push(
                    Severity::Success,
                    format!("Configuration enregistrée : {}", path.display()),
                );
            }
            Err(error) => {
                self.toasts.push(
                    Severity::Error,
                    format!("Enregistrement impossible : {error}. La saisie reste en mémoire."),
                );
            }
        }
    }

    fn launch(&mut self, ctx: &egui::Context, export: bool) {
        let settings = self.settings.clone();
        let config_path = self.config_path.clone();
        let connection = if export {
            let Some(connection) = self
                .selected_connection
                .and_then(|index| self.connections.get(index))
            else {
                self.message = "Sélectionnez une connexion S3 pour exporter.".into();
                self.toasts.push(Severity::Warning, self.message.clone());
                return;
            };
            Some(connection.clone())
        } else {
            None
        };
        let ctx = ctx.clone();
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        self.link = None;
        self.progress = None;
        self.indexed = None;
        self.restore_written = None;
        self.mean = None;
        self.kind = Some(if export {
            TransferKind::Export
        } else {
            TransferKind::Restore
        });
        self.step = 0;
        self.outcome = None;
        self.done_start = None;
        self.samples.clear();
        self.last_sample = None;
        self.copied_at = None;
        self.go(Page::Transfers);
        let restore_control = (!export).then(|| Arc::new(RestoreControl::default()));
        self.restore_control = restore_control.clone();
        self.confirm_restore_cancel = false;
        self.message = if export {
            format!(
                "Préparation de l’export…\nÉtat de reprise : {}",
                Path::new(settings.source.trim())
                    .join(EXPORT_STATE_DIRECTORY)
                    .display()
            )
        } else {
            "Lecture du manifeste…".into()
        }
        .into();
        thread::spawn(move || {
            let report = |event| {
                let _ = sender.send(event);
                ctx.request_repaint();
            };
            let task = || -> io::Result<Event> {
                if let Some(connection) = connection {
                    if let Some(path) = config_path.as_deref() {
                        s3_config::reject_config_in_source(
                            Path::new(settings.source.trim()),
                            path,
                        )?;
                    }
                    export_folder(&settings, connection, &sender, &ctx)
                } else {
                    check_https_url(&settings.manifest_url)?;
                    let written = Cell::new(0_u64);
                    let baseline = Cell::new(None);
                    let confirmed = Cell::new((0, 0));
                    let last_update = Cell::new(Instant::now());
                    let send_progress = |force| {
                        if let Some(start) = baseline.get() {
                            let at = Instant::now();
                            if force
                                || at.duration_since(last_update.get())
                                    >= Duration::from_millis(250)
                            {
                                let (done, total) = confirmed.get();
                                report(Event::Progress {
                                    message: "Restauration",
                                    done,
                                    total,
                                    written: Some(written.get()),
                                    useful: written.get().saturating_sub(start),
                                    wire: 0,
                                    at,
                                });
                                last_update.set(at);
                            }
                        }
                    };
                    let outcome = restore_https_with_phases(
                        settings.manifest_url.trim(),
                        Path::new(settings.destination.trim()),
                        restore_control.as_deref().expect("restore control"),
                        |done, total| {
                            let first = baseline.get().is_none();
                            if first {
                                baseline.set(Some(written.get()));
                            }
                            confirmed.set((done, total));
                            send_progress(first || done == total);
                        },
                        |bytes| {
                            written.set(bytes);
                            send_progress(false);
                        },
                        |phase| {
                            let step = if matches!(phase, RestorePreparation::CheckResume { .. }) {
                                2
                            } else {
                                1
                            };
                            let (message, progress, force) = match phase {
                                RestorePreparation::Create { done, total } => (
                                    "Préparation des fichiers · création".into(),
                                    Some((done, total, "entrées")),
                                    done == 0 || done == total,
                                ),
                                RestorePreparation::CheckTree { done, finished } => (
                                    format!(
                                        "Préparation des fichiers · vérification de l’arborescence · {done} entrées recensées"
                                    ),
                                    None,
                                    done == 0 || finished,
                                ),
                                RestorePreparation::CheckResume {
                                    done,
                                    total,
                                    finished,
                                } => (
                                    "Vérification de la reprise".into(),
                                    Some((done, total, "blocs vérifiés")),
                                    done == 0 || finished,
                                ),
                            };
                            let at = Instant::now();
                            if force
                                || at.duration_since(last_update.get())
                                    >= Duration::from_millis(250)
                            {
                                report(Event::Preparation(message, progress, step));
                                last_update.set(at);
                            }
                        },
                    );
                    send_progress(true);
                    let outcome = outcome?;
                    Ok(if outcome.published {
                        Event::Restored(outcome.cleanup_warning)
                    } else {
                        Event::RestoreCancelled
                    })
                }
            };
            let result = task().unwrap_or_else(|error| Event::Error(error.to_string()));
            report(Event::TransferFinished(Instant::now()));
            report(result);
        });
    }

    fn poll(&mut self) {
        let Some(receiver) = &self.receiver else {
            return;
        };
        loop {
            match receiver.try_recv() {
                Ok(Event::Status(message)) => self.message = message,
                Ok(Event::Indexing(files, bytes)) => self.indexed = Some((files, bytes)),
                Ok(Event::Preparation(message, progress, step)) => {
                    self.message = message;
                    self.progress = progress;
                    self.step = step;
                }
                Ok(Event::Progress {
                    message,
                    done,
                    total,
                    written,
                    useful,
                    wire,
                    at,
                }) => {
                    self.message = message.into();
                    self.progress = Some((done, total, "blocs"));
                    self.step = if written.is_some() { 3 } else { 1 };
                    self.done_start.get_or_insert(done);
                    self.restore_written = written;
                    let mean = self.mean.get_or_insert_with(|| TransferMean::new(at));
                    mean.useful = useful;
                    mean.wire = wire;
                    if written.is_some() && done == total {
                        mean.finish(at);
                    }
                }
                Ok(Event::TransferFinished(at)) => {
                    if let Some(mean) = &mut self.mean {
                        mean.finish(at);
                    }
                    if self.kind == Some(TransferKind::Export) {
                        self.step = 2;
                    }
                }
                Ok(Event::Exported {
                    key,
                    url,
                    access_error,
                    cleanup_warning,
                }) => {
                    self.message = match &access_error {
                        Some(error) => {
                            format!("Export enregistré. Accès public non vérifié ({error}).\n{key}")
                        }
                        None => format!("Export terminé. Accès public vérifié.\n{key}"),
                    };
                    if let Some(warning) = cleanup_warning {
                        self.message
                            .push_str(&format!("\nPlan de reprise conservé : {warning}"));
                    }
                    self.outcome = Some(if access_error.is_none() {
                        (Severity::Success, "Export terminé")
                    } else {
                        (Severity::Warning, "Export enregistré, lien non vérifié")
                    });
                    self.link = Some((url, access_error.is_none()));
                    self.receiver = None;
                    break;
                }
                Ok(Event::Restored(cleanup_warning)) => {
                    self.message = if let Some(error) = cleanup_warning {
                        format!(
                            "Restauration terminée. Les fichiers sont prêts, mais il reste un résidu du journal : {error}"
                        )
                    } else {
                        "Restauration terminée.".into()
                    };
                    self.outcome = Some((Severity::Success, "Restauration terminée"));
                    self.receiver = None;
                    break;
                }
                Ok(Event::RestoreCancelled) => {
                    self.message =
                        "Restauration annulée. Données partielles et journal supprimés.".into();
                    self.outcome = Some((Severity::Warning, "Restauration annulée"));
                    self.receiver = None;
                    break;
                }
                Ok(Event::Error(error)) => {
                    self.message = format!("Erreur : {error}");
                    self.outcome = Some((Severity::Error, "Le transfert a échoué"));
                    self.receiver = None;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.message = "Le transfert s’est arrêté.".into();
                    self.outcome = Some((Severity::Error, "Le transfert s’est arrêté"));
                    self.receiver = None;
                    break;
                }
            }
        }
    }

    fn running(&self) -> bool {
        self.receiver.is_some()
    }

    fn sidebar(&mut self, ctx: &egui::Context) {
        let p = palette(ctx);
        egui::SidePanel::left("navigation")
            .exact_width(232.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(p.sidebar)
                    .inner_margin(egui::Margin {
                        left: 8,
                        right: 8,
                        top: 18,
                        bottom: 12,
                    }),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    let (rect, _) =
                        ui.allocate_exact_size(egui::Vec2::splat(30.0), egui::Sense::hover());
                    ui.painter()
                        .rect_filled(rect, egui::CornerRadius::same(7), p.accent);
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        icon::SYNC,
                        theme::icon_font(15.0),
                        p.on_accent,
                    );
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(
                            egui::RichText::new("NetworkRepacker")
                                .font(semibold(14.5))
                                .color(p.text),
                        );
                        ui.label(
                            egui::RichText::new("Export et restauration S3")
                                .size(11.5)
                                .color(p.text_secondary),
                        );
                    });
                });
                ui.add_space(size::XL);
                ui.spacing_mut().item_spacing.y = 4.0;
                let fraction = self.progress.map(|(done, total, _)| {
                    if total == 0 {
                        1.0
                    } else {
                        done as f32 / total as f32
                    }
                });
                let items = [
                    (Page::Export, icon::UPLOAD, "Exporter", None),
                    (Page::Restore, icon::DOWNLOAD, "Restaurer", None),
                    (
                        Page::Transfers,
                        icon::SYNC,
                        "Transferts",
                        self.running().then(|| fraction.unwrap_or(0.0)),
                    ),
                    (Page::Connections, icon::SERVER, "Connexions", None),
                ];
                let mut selected_rect = None;
                for (page, glyph, label, badge) in items {
                    let selected = self.page == page;
                    let response = widgets::nav_item(ui, glyph, label, selected, badge);
                    if selected {
                        selected_rect = Some(response.rect);
                    }
                    if response.clicked() {
                        self.go(page);
                    }
                }
                if let Some(rect) = selected_rect {
                    widgets::nav_pill(ui, rect);
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    let choice = self.settings.theme;
                    if widgets::nav_item(ui, choice.icon(), choice.label(), false, None)
                        .on_hover_text("Basculer entre le thème de Windows, clair et sombre")
                        .clicked()
                    {
                        self.settings.theme = choice.next();
                        self.settings.theme.apply(ui.ctx());
                    }
                    let can_save =
                        !self.running() && self.config_path.is_some() && !self.config_blocked;
                    ui.add_enabled_ui(can_save, |ui| {
                        if widgets::nav_item(ui, icon::SAVE, "Enregistrer", false, None)
                            .on_hover_text(
                                "Enregistre les réglages et les connexions à côté de l’exécutable",
                            )
                            .clicked()
                        {
                            self.save_configuration();
                        }
                    });
                    ui.separator();
                });
            });
    }

    fn connection_selector(&mut self, ui: &mut egui::Ui, id: &str) {
        let name = self
            .selected_connection
            .and_then(|index| self.connections.get(index))
            .map_or("Aucune connexion", |connection| {
                connection.target.name.as_str()
            });
        egui::ComboBox::from_id_salt(id)
            .width(300.0)
            .selected_text(name)
            .show_ui(ui, |ui| {
                for (index, connection) in self.connections.iter().enumerate() {
                    ui.selectable_value(
                        &mut self.selected_connection,
                        Some(index),
                        &connection.target.name,
                    );
                }
            });
    }

    fn export(&mut self, ui: &mut egui::Ui) {
        widgets::page_header(
            ui,
            "Exporter",
            "Envoyez un dossier vers un stockage S3 et obtenez un lien de restauration public.",
        );
        card(ui, |ui| {
            card_title(
                ui,
                icon::CLOUD,
                "Destination",
                "Connexion S3 utilisée pour l’envoi",
            );
            if self.connections.is_empty() {
                info_bar(
                    ui,
                    Severity::Info,
                    "Aucune connexion",
                    "Créez une connexion S3 pour pouvoir exporter.",
                );
                ui.add_space(size::S);
                if button(ui, Kind::Accent, Some(icon::ADD), "Créer une connexion").clicked() {
                    self.connection_draft = Some((None, S3Connection::default()));
                    self.go(Page::Connections);
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    self.connection_selector(ui, "export-s3-connection");
                    if button(
                        ui,
                        Kind::Standard,
                        Some(icon::SERVER),
                        "Gérer les connexions",
                    )
                    .clicked()
                    {
                        self.go(Page::Connections);
                    }
                });
                if let Some(connection) = self
                    .selected_connection
                    .and_then(|i| self.connections.get(i))
                {
                    caption(ui, connection_summary(connection));
                }
            }
        });
        card(ui, |ui| {
            card_title(
                ui,
                icon::FOLDER,
                "Source",
                "Dossier à envoyer et emplacement dans le bucket",
            );
            widgets::folder_field(
                ui,
                "Dossier source",
                &mut self.settings.source,
                "C:\\Données\\Projet",
                || folder_picker::select(false).map(|folder| folder.to_string_lossy().into_owned()),
            );
            widgets::text_field(
                ui,
                "Préfixe S3 (facultatif)",
                &mut self.settings.prefix,
                "sauvegardes/projet",
                false,
            );
            let prefix = self.settings.prefix.trim().trim_matches('/');
            caption(
                ui,
                if prefix.is_empty() {
                    "Le manifeste sera publié à la racine du bucket : manifest.json".to_owned()
                } else {
                    format!("Le manifeste sera publié à {prefix}/manifest.json")
                },
            );
            let source = self.settings.source.trim();
            if !source.is_empty() {
                caption(
                    ui,
                    format!(
                        "État de reprise : {}",
                        Path::new(source).join(EXPORT_STATE_DIRECTORY).display()
                    ),
                );
            }
        });
        ui.add_space(size::XS);
        let ready = self.selected_connection.is_some() && !self.settings.source.trim().is_empty();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled_ui(ready, |ui| {
                    button(ui, Kind::Accent, Some(icon::UPLOAD), "Exporter / reprendre")
                })
                .inner
                .clicked()
            {
                self.launch(ui.ctx(), true);
            }
            if !ready {
                caption(ui, "Choisissez une connexion et un dossier source.");
            }
        });
    }

    fn restore(&mut self, ui: &mut egui::Ui) {
        widgets::page_header(
            ui,
            "Restaurer",
            "Reconstituez un dossier à partir d’un lien public, sans clé d’accès.",
        );
        card(ui, |ui| {
            card_title(
                ui,
                icon::LINK,
                "Lien de l’export",
                "URL HTTPS du manifeste publiée par l’export",
            );
            widgets::text_field(
                ui,
                "URL du manifeste",
                &mut self.settings.manifest_url,
                "https://…/manifest.json",
                false,
            );
        });
        card(ui, |ui| {
            card_title(
                ui,
                icon::FOLDER,
                "Destination",
                "Nouveau dossier où reconstituer les fichiers",
            );
            widgets::folder_field(
                ui,
                "Nouveau dossier de destination",
                &mut self.settings.destination,
                "D:\\Restauration\\Projet",
                || {
                    folder_picker::select(true).map(|folder| {
                        folder
                            .join("NetworkRepacker-restaure")
                            .to_string_lossy()
                            .into_owned()
                    })
                },
            );
            caption(
                ui,
                "Un dossier existant n’est jamais écrasé. La restauration peut être mise en pause et reprise.",
            );
        });
        ui.add_space(size::XS);
        let ready = !self.settings.manifest_url.trim().is_empty()
            && !self.settings.destination.trim().is_empty();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled_ui(ready, |ui| {
                    button(
                        ui,
                        Kind::Accent,
                        Some(icon::DOWNLOAD),
                        "Restaurer / reprendre",
                    )
                })
                .inner
                .clicked()
            {
                self.launch(ui.ctx(), false);
            }
            if !ready {
                caption(
                    ui,
                    "Renseignez l’URL du manifeste et le dossier de destination.",
                );
            }
        });
    }

    fn connections_page(&mut self, ui: &mut egui::Ui) {
        let p = palette(ui.ctx());
        widgets::page_header(
            ui,
            "Connexions",
            "Comptes S3 utilisés pour l’export. Les clés sont chiffrées pour votre session Windows.",
        );
        if let Some(status) = &self.config_status {
            info_bar(ui, Severity::Warning, "Configuration", status);
            ui.add_space(size::M);
        }
        ui.horizontal_wrapped(|ui| {
            if button(ui, Kind::Accent, Some(icon::ADD), "Nouvelle connexion").clicked() {
                self.connection_draft = Some((None, S3Connection::default()));
                self.connection_error = None;
            }
            let can_save = self.config_path.is_some() && !self.config_blocked;
            if ui
                .add_enabled_ui(can_save, |ui| {
                    button(
                        ui,
                        Kind::Standard,
                        Some(icon::SAVE),
                        "Enregistrer la configuration",
                    )
                })
                .inner
                .clicked()
            {
                self.save_configuration();
            }
        });
        caption(
            ui,
            "Les changements restent en mémoire jusqu’à l’enregistrement de la configuration.",
        );
        ui.add_space(size::M);
        if self.connections.is_empty() {
            card(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(size::L);
                    ui.label(
                        egui::RichText::new(icon::SERVER)
                            .font(theme::icon_font(32.0))
                            .color(p.text_secondary),
                    );
                    ui.label(
                        egui::RichText::new("Aucune connexion")
                            .font(semibold(16.0))
                            .color(p.text),
                    );
                    caption(
                        ui,
                        "Ajoutez un endpoint, un bucket et des clés d’accès pour commencer.",
                    );
                    ui.add_space(size::L);
                });
            });
        }
        let mut action = None;
        for (index, connection) in self.connections.iter().enumerate() {
            let selected = self.selected_connection == Some(index);
            widgets::card_frame(p)
                .inner_margin(egui::Margin::symmetric(16, 12))
                .stroke(egui::Stroke::new(
                    1.0,
                    if selected {
                        p.accent.gamma_multiply(0.6)
                    } else {
                        p.stroke
                    },
                ))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::icon_button(ui, icon::DELETE, "Supprimer…").clicked() {
                            action = Some((index, 2));
                        }
                        if widgets::icon_button(ui, icon::EDIT, "Modifier").clicked() {
                            action = Some((index, 1));
                        }
                        if selected {
                            widgets::pill(ui, "Sélectionnée", p.accent, p.accent_soft);
                        } else if button(ui, Kind::Subtle, None, "Utiliser").clicked() {
                            action = Some((index, 0));
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let (rect, _) = ui
                                .allocate_exact_size(egui::Vec2::splat(36.0), egui::Sense::hover());
                            ui.painter().rect_filled(
                                rect,
                                egui::CornerRadius::same(6),
                                p.accent_soft,
                            );
                            ui.painter().text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                icon::SERVER,
                                theme::icon_font(17.0),
                                p.accent,
                            );
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&connection.target.name)
                                            .font(semibold(14.5))
                                            .color(p.text),
                                    )
                                    .truncate(),
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(connection_summary(connection))
                                            .size(12.5)
                                            .color(p.text_secondary),
                                    )
                                    .truncate(),
                                );
                            });
                        });
                    });
                });
            ui.add_space(size::S);
        }
        match action {
            Some((index, 0)) => self.selected_connection = Some(index),
            Some((index, 1)) => {
                self.connection_draft = Some((Some(index), self.connections[index].clone()));
                self.connection_error = None;
            }
            Some((index, _)) => self.confirm_delete_connection = Some(index),
            None => {}
        }
    }

    fn connection_dialogs(&mut self, ctx: &egui::Context) {
        let p = palette(ctx);
        if let Some(index) = self.confirm_delete_connection {
            let name = self.connections[index].target.name.clone();
            let mut close = false;
            let modal = dialog(ctx, "delete-connection", |ui| {
                ui.label(
                    egui::RichText::new(format!("Supprimer « {name} » ?"))
                        .font(semibold(20.0))
                        .color(p.text),
                );
                ui.add_space(size::S);
                ui.label("La connexion sera retirée de la liste. Enregistrez la configuration pour rendre la suppression définitive.");
                ui.add_space(size::L);
                dialog_buttons(ui, |ui| {
                    if button(ui, Kind::Standard, None, "Annuler").clicked() {
                        close = true;
                    }
                    if button(ui, Kind::Danger, Some(icon::DELETE), "Supprimer").clicked() {
                        self.connections.remove(index);
                        self.selected_connection = if self.connections.is_empty() {
                            None
                        } else {
                            Some(index.min(self.connections.len() - 1))
                        };
                        self.toasts
                            .push(Severity::Info, format!("Connexion « {name} » supprimée."));
                        close = true;
                    }
                });
            });
            if close || modal.should_close() {
                self.confirm_delete_connection = None;
            }
        }
        let Some((editing, _)) = &self.connection_draft else {
            return;
        };
        let title = if editing.is_some() {
            "Modifier la connexion"
        } else {
            "Nouvelle connexion"
        };
        let mut apply = false;
        let mut cancel = false;
        let modal = dialog(ctx, "connection-editor", |ui| {
            let (_, connection) = self.connection_draft.as_mut().unwrap();
            ui.label(
                egui::RichText::new(title)
                    .font(semibold(20.0))
                    .color(p.text),
            );
            ui.add_space(size::M);
            egui::ScrollArea::vertical()
                .max_height(ctx.screen_rect().height() - 240.0)
                .show(ui, |ui| {
                    widgets::text_field(
                        ui,
                        "Nom",
                        &mut connection.target.name,
                        "Mon stockage",
                        false,
                    );
                    ui.add_space(size::S);
                    ui.label(
                        egui::RichText::new("Stockage")
                            .font(semibold(14.0))
                            .color(p.text),
                    );
                    widgets::text_field(
                        ui,
                        "Endpoint S3 (HTTPS)",
                        &mut connection.target.endpoint,
                        "https://s3.exemple.com",
                        false,
                    );
                    ui.columns(2, |columns| {
                        widgets::text_field(
                            &mut columns[0],
                            "Bucket",
                            &mut connection.target.bucket,
                            "mon-bucket",
                            false,
                        );
                        widgets::text_field(
                            &mut columns[1],
                            "Région",
                            &mut connection.target.region,
                            "us-east-1",
                            false,
                        );
                    });
                    widgets::text_field(
                        ui,
                        "URL publique du bucket (facultative)",
                        &mut connection.target.public_base,
                        "https://public.exemple.com/mon-bucket",
                        false,
                    );
                    ui.add_space(size::S);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(icon::LOCK)
                                .font(theme::icon_font(13.0))
                                .color(p.text_secondary),
                        );
                        ui.label(
                            egui::RichText::new("Identifiants")
                                .font(semibold(14.0))
                                .color(p.text),
                        );
                    });
                    widgets::text_field(ui, "Access Key ID", &mut connection.keys.id, "", true);
                    widgets::text_field(
                        ui,
                        "Secret Access Key",
                        &mut connection.keys.secret,
                        "",
                        true,
                    );
                    widgets::text_field(
                        ui,
                        "Jeton de session (facultatif)",
                        &mut connection.keys.token,
                        "",
                        true,
                    );
                });
            if let Some(error) = &self.connection_error {
                ui.add_space(size::S);
                info_bar(ui, Severity::Error, "", error);
            }
            ui.add_space(size::L);
            dialog_buttons(ui, |ui| {
                cancel = button(ui, Kind::Standard, None, "Annuler").clicked();
                apply = button(ui, Kind::Accent, Some(icon::CHECK), "Appliquer").clicked();
            });
        });
        if apply {
            let (index, connection) = self.connection_draft.as_mut().unwrap();
            let name = connection.target.name.trim().to_owned();
            let result = if name.is_empty() {
                Err(io::Error::other("Renseignez le nom de la connexion."))
            } else if self.connections.iter().enumerate().any(|(i, other)| {
                Some(i) != *index && other.target.name.eq_ignore_ascii_case(&name)
            }) {
                Err(io::Error::other("Ce nom de connexion est déjà utilisé."))
            } else {
                validate_connection(connection)
            };
            match result {
                Ok(()) => {
                    connection.target.name = name;
                    let (index, connection) = self.connection_draft.take().unwrap();
                    let index = if let Some(index) = index {
                        self.connections[index] = connection;
                        index
                    } else {
                        self.connections.push(connection);
                        self.connections.len() - 1
                    };
                    self.selected_connection = Some(index);
                    self.connection_error = None;
                    self.toasts.push(
                        Severity::Success,
                        "Connexion appliquée. Pensez à enregistrer la configuration.",
                    );
                }
                Err(error) => self.connection_error = Some(error.to_string()),
            }
        } else if cancel || modal.should_close() {
            self.connection_draft = None;
            self.connection_error = None;
        }
    }

    fn sample_rate(&mut self) {
        let Some(mean) = &self.mean else { return };
        if !self.running() || mean.finished.is_some() || mean.pause_started.is_some() {
            self.last_sample = None;
            return;
        }
        let now = Instant::now();
        match self.last_sample {
            None => self.last_sample = Some((now, mean.useful)),
            Some((at, bytes)) => {
                let dt = now.duration_since(at).as_secs_f32();
                if dt >= 1.0 {
                    let rate = mean.useful.saturating_sub(bytes) as f32 / dt / 1e6;
                    let smoothed = self
                        .samples
                        .back()
                        .map_or(rate, |last| last * 0.5 + rate * 0.5);
                    if self.samples.len() == SAMPLE_CAPACITY {
                        self.samples.pop_front();
                    }
                    self.samples.push_back(smoothed);
                    self.last_sample = Some((now, mean.useful));
                }
            }
        }
    }

    fn transfers(&mut self, ui: &mut egui::Ui) {
        let p = palette(ui.ctx());
        let Some(kind) = self.kind else {
            widgets::page_header(
                ui,
                "Transferts",
                "Suivez l’avancement des exports et des restaurations.",
            );
            card(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(size::XL);
                    let (rect, _) =
                        ui.allocate_exact_size(egui::Vec2::splat(64.0), egui::Sense::hover());
                    ui.painter()
                        .circle_filled(rect.center(), 32.0, p.accent_soft);
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        icon::SYNC,
                        theme::icon_font(28.0),
                        p.accent,
                    );
                    ui.add_space(size::S);
                    ui.label(
                        egui::RichText::new("Aucun transfert en cours")
                            .font(semibold(17.0))
                            .color(p.text),
                    );
                    caption(
                        ui,
                        "Lancez un export ou une restauration pour suivre sa progression ici.",
                    );
                    ui.add_space(size::M);
                    ui.horizontal(|ui| {
                        let width = 300.0;
                        ui.add_space(((ui.available_width() - width) / 2.0).max(0.0));
                        if button(ui, Kind::Accent, Some(icon::UPLOAD), "Exporter un dossier")
                            .clicked()
                        {
                            self.go(Page::Export);
                        }
                        if button(ui, Kind::Standard, Some(icon::DOWNLOAD), "Restaurer").clicked() {
                            self.go(Page::Restore);
                        }
                    });
                    ui.add_space(size::XL);
                });
            });
            if !self.message.is_empty() {
                info_bar(ui, Severity::Warning, "", &self.message);
            }
            return;
        };
        let running = self.running();
        let state = self
            .restore_control
            .as_ref()
            .filter(|_| running)
            .map(|control| control.state());
        if let (Some(mean), Some(state)) = (&mut self.mean, state) {
            mean.set_paused(state == RestoreState::Paused, Instant::now());
        }
        let paused = matches!(state, Some(RestoreState::Paused | RestoreState::Pausing));
        let step = if state == Some(RestoreState::Publishing) {
            4
        } else {
            self.step
        };
        let step_state = match self.outcome {
            Some((Severity::Error, _)) => StepState::Failed,
            Some((Severity::Warning, _)) if kind == TransferKind::Restore => StepState::Failed,
            Some(_) => StepState::Done,
            None if paused => StepState::Paused,
            None => StepState::Running,
        };
        let (title, subtitle) = match (kind, running) {
            (TransferKind::Export, true) => ("Export en cours", "Envoi du dossier vers S3"),
            (TransferKind::Restore, true) => (
                "Restauration en cours",
                "Téléchargement et reconstitution du dossier",
            ),
            (TransferKind::Export, false) => ("Export", "Dernier export de cette session"),
            (TransferKind::Restore, false) => {
                ("Restauration", "Dernière restauration de cette session")
            }
        };
        widgets::page_header(ui, title, subtitle);

        card(ui, |ui| {
            widgets::stepper(ui, kind.steps(), step, step_state);
        });

        if let Some((severity, title)) = self.outcome {
            info_bar(ui, severity, title, &self.message);
            ui.add_space(size::M);
        }

        if let Some((url, verified)) = self.link.clone() {
            card(ui, |ui| {
                card_title(
                    ui,
                    icon::LINK,
                    "Lien de restauration",
                    if verified {
                        "Accès public vérifié : partagez ce lien avec le destinataire."
                    } else {
                        "Accès public non vérifié : contrôlez les droits du bucket avant de partager."
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let copied = self
                        .copied_at
                        .is_some_and(|at| at.elapsed() < Duration::from_secs(2));
                    let (glyph, label) = if copied {
                        (icon::CHECK, "Copié")
                    } else if verified {
                        (icon::COPY, "Copier le lien")
                    } else {
                        (icon::COPY, "Copier l’URL")
                    };
                    if button(ui, Kind::Accent, Some(glyph), label).clicked() {
                        ui.ctx().copy_text(url.clone());
                        self.copied_at = Some(Instant::now());
                        self.toasts
                            .push(Severity::Success, "Lien copié dans le presse-papiers.");
                    }
                    let mut shown = url.as_str();
                    ui.add(
                        egui::TextEdit::singleline(&mut shown)
                            .desired_width(ui.available_width())
                            .min_size(egui::vec2(0.0, size::CONTROL_HEIGHT))
                            .margin(egui::Margin::symmetric(10, 7))
                            .vertical_align(egui::Align::Center),
                    );
                    if copied {
                        ui.ctx().request_repaint_after(Duration::from_millis(250));
                    }
                });
            });
        }

        let fraction = self.progress.map(|(done, total, _)| {
            if total == 0 {
                1.0
            } else {
                done as f32 / total as f32
            }
        });
        let shown = fraction.map(|f| {
            ui.ctx()
                .animate_value_with_time(egui::Id::new("progress-smooth"), f, 0.5)
        });
        if let (Some(f), Some(s)) = (fraction, shown)
            && (f - s).abs() > 0.0005
        {
            widgets::animate(ui);
        }
        let ring_color = match step_state {
            StepState::Failed => p.critical,
            StepState::Done => p.success,
            StepState::Paused => p.caution,
            StepState::Running => p.accent,
        };
        card(ui, |ui| {
            let layout = if ui.available_width() < 480.0 {
                egui::Layout::top_down(egui::Align::Min)
            } else {
                egui::Layout::left_to_right(egui::Align::Min)
            };
            ui.with_layout(layout, |ui| {
                let center = shown.map_or_else(
                    || "…".to_owned(),
                    |f| format!("{:.0} %", (f * 100.0).floor()),
                );
                let sub = self
                    .progress
                    .map(|(done, total, unit)| format!("{done} / {total} {unit}"))
                    .unwrap_or_default();
                let indeterminate = running && shown.is_none();
                widgets::progress_ring(
                    ui,
                    if indeterminate {
                        None
                    } else {
                        Some(shown.unwrap_or(0.0))
                    },
                    150.0,
                    ring_color,
                    if indeterminate { "" } else { &center },
                    &sub,
                );
                ui.add_space(size::L);
                ui.vertical(|ui| {
                    ui.add_space(size::S);
                    let headline = if paused {
                        "En pause"
                    } else if running {
                        self.message.lines().next().unwrap_or("")
                    } else {
                        self.outcome.map_or("", |(_, title)| title)
                    };
                    ui.label(
                        egui::RichText::new(headline)
                            .font(semibold(18.0))
                            .color(p.text),
                    );
                    if let Some((files, bytes)) = self.indexed {
                        caption(
                            ui,
                            format!("{files} fichiers recensés · {}", format_size(bytes)),
                        );
                    }
                    if let Some(bytes) = self.restore_written {
                        caption(ui, format!("{} logiques écrits", format_size(bytes)));
                    }
                    if running {
                        for line in self.message.lines().skip(1) {
                            caption(ui, line);
                        }
                    }
                    ui.add_space(size::M);
                    self.restore_controls(ui, state);
                });
            });
        });

        if let Some(mean) = &self.mean {
            let elapsed = mean.elapsed(Instant::now());
            let seconds = elapsed.as_secs_f64();
            let rate = |bytes: u64| {
                if seconds > 0.0 {
                    bytes as f64 / seconds / 1e6
                } else {
                    0.0
                }
            };
            let remaining = match (self.progress, self.done_start) {
                (Some((done, total, _)), Some(start))
                    if running && done > start && done < total =>
                {
                    let per = seconds / (done - start) as f64;
                    Some(format!(
                        "≈ {} restantes",
                        format_duration(per * (total - done) as f64)
                    ))
                }
                _ => None,
            };
            let mut tiles: Vec<(char, &str, String, String, &str)> = vec![(
                icon::SPEED,
                "Débit moyen utile",
                format!("{:.1} Mo/s", rate(mean.useful)),
                format!("{} traités", format_size(mean.useful)),
                "Octets utiles (après décompression) par seconde, hors préparation et pause.",
            )];
            if self.restore_control.is_none() {
                tiles.push((
                    icon::UPLOAD,
                    "Débit réseau (PUT)",
                    format!("{:.1} Mo/s", rate(mean.wire)),
                    format!("{} envoyés", format_size(mean.wire)),
                    "Corps des PUT de blocs confirmés cette session. Les en-têtes et autres requêtes sont exclus.",
                ));
                let savings = if mean.useful != 0 {
                    format!(
                        "{:.0} %",
                        (1.0 - mean.wire as f64 / mean.useful as f64) * 100.0
                    )
                } else {
                    "—".into()
                };
                tiles.push((
                    icon::COMPRESS,
                    "Économie",
                    savings,
                    format!("{} d’origine", format_size(mean.useful)),
                    "Corps des PUT de blocs confirmés cette session et taille originale de ces mêmes blocs. Les blocs déjà présents, les autres requêtes et les en-têtes sont exclus.",
                ));
            }
            tiles.push((
                icon::CLOCK,
                "Durée de transfert",
                format_duration(seconds),
                remaining.unwrap_or_else(|| {
                    if running {
                        "Hors pause".into()
                    } else {
                        "Terminé".into()
                    }
                }),
                "Temps de transfert hors préparation et pause.",
            ));
            let columns = if ui.available_width() > 680.0 {
                tiles.len()
            } else {
                2
            };
            for row in tiles.chunks(columns) {
                ui.columns(columns, |cols| {
                    for (col, (glyph, label, value, detail, hint)) in cols.iter_mut().zip(row) {
                        col.scope(|ui| widgets::stat_tile(ui, *glyph, label, value, detail))
                            .response
                            .on_hover_text(*hint);
                    }
                });
                ui.add_space(size::S);
            }
            ui.add_space(size::XS);
            if !self.samples.is_empty() || running {
                card(ui, |ui| {
                    let peak = self.samples.iter().copied().fold(0.0_f32, f32::max);
                    let current = self.samples.back().copied().unwrap_or(0.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new("Débit utile instantané")
                                .font(semibold(14.5))
                                .color(p.text),
                        );
                    });
                    caption(
                        ui,
                        format!(
                            "60 dernières secondes, lissé · actuel {current:.1} Mo/s · pic {peak:.1} Mo/s"
                        ),
                    );
                    ui.add_space(size::S);
                    let samples: Vec<f32> = self.samples.iter().copied().collect();
                    widgets::sparkline(ui, &samples, SAMPLE_CAPACITY, 110.0, ring_color);
                });
            }
            if running && mean.finished.is_none() && mean.pause_started.is_none() {
                ui.ctx().request_repaint_after(Duration::from_millis(250));
            }
        }
    }

    fn restore_controls(&mut self, ui: &mut egui::Ui, state: Option<RestoreState>) {
        let (Some(control), Some(state)) = (self.restore_control.clone(), state) else {
            return;
        };
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        ui.horizontal_wrapped(|ui| {
            match state {
                RestoreState::Running => {
                    if button(ui, Kind::Standard, Some(icon::PAUSE), "Pause").clicked() {
                        control.pause();
                    }
                }
                RestoreState::Pausing => {
                    ui.add(egui::Spinner::new().size(16.0));
                    caption(ui, "Mise en pause…");
                }
                RestoreState::Paused => {
                    if button(ui, Kind::Accent, Some(icon::PLAY), "Reprendre").clicked() {
                        control.resume();
                        if let Some(mean) = &mut self.mean {
                            mean.set_paused(false, Instant::now());
                        }
                    }
                }
                RestoreState::Cancelling => {
                    ui.add(egui::Spinner::new().size(16.0));
                    caption(ui, "Annulation en cours…");
                }
                RestoreState::Publishing => {
                    ui.add(egui::Spinner::new().size(16.0));
                    caption(ui, "Publication locale…");
                }
            }
            if matches!(
                state,
                RestoreState::Running | RestoreState::Pausing | RestoreState::Paused
            ) && button(
                ui,
                Kind::Subtle,
                Some(icon::CANCEL),
                "Annuler et supprimer…",
            )
            .clicked()
            {
                self.confirm_restore_cancel = true;
            }
        });
        if self.confirm_restore_cancel
            && !matches!(state, RestoreState::Publishing | RestoreState::Cancelling)
        {
            let p = palette(ui.ctx());
            let mut close = false;
            let modal = dialog(ui.ctx(), "cancel-restore", |ui| {
                ui.label(
                    egui::RichText::new("Annuler la restauration ?")
                        .font(semibold(20.0))
                        .color(p.text),
                );
                ui.add_space(size::S);
                ui.label(
                    "Les données partielles et le journal de cette restauration seront supprimés.",
                );
                ui.add_space(size::L);
                dialog_buttons(ui, |ui| {
                    if button(ui, Kind::Standard, None, "Conserver la restauration").clicked() {
                        close = true;
                    }
                    if button(ui, Kind::Danger, Some(icon::DELETE), "Annuler et supprimer")
                        .clicked()
                    {
                        control.cancel();
                        close = true;
                    }
                });
            });
            if close || modal.should_close() {
                self.confirm_restore_cancel = false;
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        self.sample_rate();
        let p = palette(ctx);
        self.sidebar(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.background))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        egui::Frame::new()
                        .inner_margin(egui::Margin { left: 36, right: 36, top: 28, bottom: 28 })
                        .show(ui, |ui| {
                            ui.set_max_width(920.0);
                            widgets::entrance(ui, self.page_since);
                            let locked = self.running();
                            match self.page {
                                Page::Export => {
                                    ui.add_enabled_ui(!locked, |ui| self.export(ui));
                                }
                                Page::Restore => {
                                    ui.add_enabled_ui(!locked, |ui| self.restore(ui));
                                }
                                Page::Connections => {
                                    ui.add_enabled_ui(!locked, |ui| self.connections_page(ui));
                                }
                                Page::Transfers => self.transfers(ui),
                            }
                            if locked && self.page != Page::Transfers {
                                ui.add_space(size::M);
                                info_bar(
                                    ui,
                                    Severity::Info,
                                    "Transfert en cours",
                                    "Les réglages sont verrouillés jusqu’à la fin du transfert.",
                                );
                            }
                        });
                    });
            });
        if !self.running() {
            self.connection_dialogs(ctx);
        }
        self.toasts.show(ctx);
    }
}

fn dialog<R>(
    ctx: &egui::Context,
    id: &str,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::ModalResponse<R> {
    let p = palette(ctx);
    egui::Modal::new(egui::Id::new(id))
        .backdrop_color(egui::Color32::from_black_alpha(if p.dark {
            120
        } else {
            70
        }))
        .frame(
            egui::Frame::new()
                .fill(p.card)
                .stroke(egui::Stroke::new(1.0, p.stroke))
                .corner_radius(egui::CornerRadius::same(size::RADIUS_CARD))
                .shadow(ctx.style().visuals.window_shadow)
                .inner_margin(egui::Margin::same(size::XL as i8)),
        )
        .show(ctx, |ui| {
            ui.set_width(460.0);
            add(ui)
        })
}

fn dialog_buttons(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.horizontal(add);
    });
}

fn connection_summary(connection: &S3Connection) -> String {
    let host = reqwest::Url::parse(connection.target.endpoint.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| connection.target.endpoint.trim().to_owned());
    [
        connection.target.bucket.trim(),
        host.as_str(),
        connection.target.region.trim(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" · ")
}

fn format_size(bytes: u64) -> String {
    let (divisor, unit) = match bytes {
        b if b >= 1_000_000_000_000 => (1e12, "To"),
        b if b >= 1_000_000_000 => (1e9, "Go"),
        b if b >= 1_000_000 => (1e6, "Mo"),
        b if b >= 1_000 => (1e3, "ko"),
        _ => return format!("{bytes} o"),
    };
    format!("{:.2} {unit}", bytes as f64 / divisor).replace('.', ",")
}

fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{h} h {m:02} min")
    } else if m > 0 {
        format!("{m} min {s:02} s")
    } else {
        format!("{s} s")
    }
}

fn export_folder(
    s: &Settings,
    connection: S3Connection,
    sender: &Sender<Event>,
    ctx: &egui::Context,
) -> io::Result<Event> {
    validate_connection(&connection)?;
    let target = connection.target;
    let keys = connection.keys;
    let endpoint = target.endpoint.trim();
    let bucket = target.bucket.trim();
    let source = s.source.trim();
    let prefix = s.prefix.trim();
    let region = target.region.trim();
    if source.is_empty() {
        return Err(io::Error::other("Renseignez le dossier source."));
    }
    let public = if target.public_base.trim().is_empty() {
        format!("{}/{bucket}", endpoint.trim_end_matches('/'))
    } else {
        target.public_base.trim().trim_end_matches('/').to_owned()
    };
    let resolved = reqwest::Url::parse(&public)
        .map_err(|_| io::Error::other("URL publique de base invalide"))?;
    if resolved.scheme() != "https"
        || !resolved.has_host()
        || !resolved.username().is_empty()
        || resolved.password().is_some()
        || resolved.query().is_some()
        || resolved.fragment().is_some()
    {
        return Err(io::Error::other(
            "Saisissez une URL de base HTTPS sans identifiants, paramètres ni fragment.",
        ));
    }
    let credentials = Credentials::new(
        keys.id.trim().to_owned(),
        keys.secret,
        (!keys.token.is_empty()).then_some(keys.token),
        None,
        "NetworkRepacker",
    );
    let upload = S3Upload::new(endpoint, bucket, region, credentials)?;
    let status = |message: String| {
        let _ = sender.send(Event::Status(message));
        ctx.request_repaint();
    };
    status(format!(
        "Indexation avant l’envoi…\nÉtat de reprise : {}",
        Path::new(source).join(EXPORT_STATE_DIRECTORY).display()
    ));
    let mut last_update = Instant::now();
    let (key, cleanup_warning) = upload.upload_from_source_state(
        Path::new(source),
        prefix,
        DEFAULT_BLOCK_SIZE,
        |files, bytes| {
            let _ = sender.send(Event::Indexing(files, bytes));
            ctx.request_repaint();
        },
        |done, total, wire, useful| {
            let at = Instant::now();
            if done == 0
                || done == total
                || at.duration_since(last_update) >= Duration::from_millis(250)
            {
                let _ = sender.send(Event::Progress {
                    message: "Envoi vers S3",
                    done,
                    total,
                    written: None,
                    useful,
                    wire,
                    at,
                });
                last_update = at;
                ctx.request_repaint();
            }
        },
    )?;
    let _ = sender.send(Event::TransferFinished(Instant::now()));
    let url = format!("{public}/{key}");
    status("Vérification du lien public…".into());
    let access_error = verify_public_access(&url)
        .err()
        .map(|error| error.to_string());
    Ok(Event::Exported {
        key,
        url,
        access_error,
        cleanup_warning,
    })
}

fn main() -> eframe::Result {
    eframe::run_native(
        "NetworkRepacker",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("NetworkRepacker")
                .with_inner_size([1060.0, 740.0])
                .with_min_inner_size([760.0, 540.0]),
            ..Default::default()
        },
        Box::new(|cc| {
            let app = App::new(s3_config::beside_executable());
            theme::install(&cc.egui_ctx, app.settings.theme);
            Ok(Box::new(app))
        }),
    )
}

fn validate_connection(connection: &S3Connection) -> io::Result<()> {
    if [
        &connection.target.endpoint,
        &connection.target.bucket,
        &connection.target.region,
        &connection.keys.id,
        &connection.keys.secret,
    ]
    .iter()
    .any(|value| value.trim().is_empty())
    {
        return Err(io::Error::other(
            "Renseignez les clés S3, l’endpoint, le bucket et la région.",
        ));
    }
    check_https_url(&connection.target.endpoint)?;
    check_https_url(&connection.target.public_base)
}

fn check_https_url(value: &str) -> io::Result<()> {
    if !value.trim().is_empty() {
        let url = reqwest::Url::parse(value.trim())
            .map_err(|_| io::Error::other("Une URL saisie est invalide."))?;
        if url.scheme() != "https"
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(io::Error::other(
                "Utilisez des URL HTTPS sans identifiants, paramètres ni fragment.",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod smoke {
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};

    fn run(app: &mut App, export: bool) -> io::Result<()> {
        app.launch(&egui::Context::default(), export);
        let limit = Instant::now() + Duration::from_secs(90);
        while app.receiver.is_some() && Instant::now() < limit {
            thread::sleep(Duration::from_millis(20));
            app.poll();
        }
        if app.receiver.is_some()
            || app.message.starts_with("Erreur")
            || app.message == "Le transfert s’est arrêté."
        {
            return Err(io::Error::other(app.message.clone()));
        }
        Ok(())
    }

    #[test]
    #[ignore = "Requires authorized S3 credentials, endpoint and bucket"]
    fn application_round_trip() -> io::Result<()> {
        let temp = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target"))?;
        let src = temp.path().join("source");
        let dst = temp.path().join("restored");
        fs::create_dir_all(src.join("nested/empty"))?;
        let original = b"NetworkRepacker desktop smoke: synthetic data only";
        fs::write(src.join("nested/data.txt"), original)?;
        fs::write(src.join("empty.txt"), [])?;
        let setting = |name| {
            std::env::var(format!("NETWORKREPACKER_TEST_S3_{name}"))
                .map_err(|_| io::Error::other("Paramètre de smoke S3 absent"))
        };
        let state = temp.path().join(s3_config::FILE_NAME);
        let mut app = App::new(Ok(state.clone()));
        app.settings.source = src.to_string_lossy().into_owned();
        app.settings.destination = dst.to_string_lossy().into_owned();
        let mut connection = S3Connection::default();
        connection.target.name = "Smoke".into();
        connection.keys.id = setting("ACCESS_KEY_ID")?;
        connection.keys.secret = setting("SECRET_ACCESS_KEY")?;
        connection.keys.token = setting("SESSION_TOKEN").unwrap_or_default();
        connection.target.endpoint = setting("ENDPOINT")?;
        connection.target.bucket = setting("BUCKET")?;
        connection.target.region = setting("REGION")?;
        app.connections.push(connection);
        app.selected_connection = Some(0);
        app.settings.prefix = "networkrepacker-test".into();
        run(&mut app, true)?;
        eprintln!("{}", app.message);
        let (url, verified) = app
            .link
            .take()
            .ok_or_else(|| io::Error::other("Lien absent"))?;
        eprintln!("Lien de smoke : {url}. Vérification publique : {verified}.");
        app.save_configuration();
        let mut relaunched = App::new(Ok(state));
        assert!(
            relaunched.connections[0].keys.id == app.connections[0].keys.id
                && relaunched.connections[0].keys.secret == app.connections[0].keys.secret
        );
        assert_eq!(relaunched.settings.source, app.settings.source);
        relaunched.settings.manifest_url = url;
        run(&mut relaunched, false)?;
        assert_eq!(fs::read(dst.join("nested/data.txt"))?, original);
        assert!(dst.join("nested/empty").is_dir());
        assert_eq!(fs::metadata(dst.join("empty.txt"))?.len(), 0);
        eprintln!(
            "Export et restauration anonymes via les actions de l’application : 50 octets, fichier et dossier vides conservés."
        );
        Ok(())
    }
}
