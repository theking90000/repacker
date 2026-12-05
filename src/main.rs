#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod folder_picker;
mod s3_config;

use std::{
    cell::Cell,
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

#[derive(Default, PartialEq)]
enum Page {
    #[default]
    Export,
    Restore,
    Transfers,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    source: String,
    prefix: String,
    manifest_url: String,
    destination: String,
}

enum Event {
    Status(String),
    Indexing(usize, u64),
    Preparation(String, Option<(usize, usize, &'static str)>),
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
    manage_connections: bool,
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
            manage_connections: false,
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
                self.config_status =
                    Some(format!("Configuration enregistrée : {}", path.display()));
            }
            Err(error) => {
                self.config_status = Some(format!(
                    "Enregistrement impossible : {error}. La saisie reste en mémoire."
                ));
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
        let restore_control = (!export).then(|| Arc::new(RestoreControl::default()));
        self.restore_control = restore_control.clone();
        self.confirm_restore_cancel = false;
        self.message = if export {
            format!(
                "État de reprise de l’export : {}",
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
                                report(Event::Preparation(message, progress));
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
                Ok(Event::Preparation(message, progress)) => {
                    self.message = message;
                    self.progress = progress;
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
                    self.receiver = None;
                    break;
                }
                Ok(Event::RestoreCancelled) => {
                    self.message =
                        "Restauration annulée. Données partielles et journal supprimés.".into();
                    self.receiver = None;
                    break;
                }
                Ok(Event::Error(error)) => {
                    self.message = format!("Erreur : {error}");
                    self.receiver = None;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.message = "Le transfert s’est arrêté.".into();
                    self.receiver = None;
                    break;
                }
            }
        }
    }

    fn export(&mut self, ui: &mut egui::Ui) {
        ui.heading("Exporter un dossier");
        self.connection_selector(ui, "export-s3-connection");
        if ui.button("Gérer les connexions…").clicked() {
            self.manage_connections = true;
        }
        directory_field(ui, "Dossier source", &mut self.settings.source, false);
        field(ui, "Préfixe S3 (facultatif)", &mut self.settings.prefix);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    self.selected_connection.is_some() && !self.manage_connections,
                    egui::Button::new("Exporter / reprendre"),
                )
                .clicked()
            {
                self.launch(ui.ctx(), true);
            }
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

    fn connection_window(&mut self, ctx: &egui::Context) {
        if !self.manage_connections {
            return;
        }
        let mut open = true;
        egui::Window::new("Connexions S3").open(&mut open).vscroll(true).show(ctx, |ui| {
            ui.add_enabled_ui(self.receiver.is_none(), |ui| {
                if let Some(index) = self.confirm_delete_connection {
                    ui.label(format!("Supprimer la connexion « {} » ?", self.connections[index].target.name));
                    ui.horizontal(|ui| {
                        if ui.button("Confirmer la suppression").clicked() {
                            self.connections.remove(index);
                            self.selected_connection = if self.connections.is_empty() { None } else {
                                Some(index.min(self.connections.len() - 1))
                            };
                            self.confirm_delete_connection = None;
                        }
                        if ui.button("Annuler").clicked() { self.confirm_delete_connection = None; }
                    });
                } else if let Some((index, connection)) = &mut self.connection_draft {
                    field(ui, "Nom", &mut connection.target.name);
                    field(ui, "Endpoint S3 (HTTPS)", &mut connection.target.endpoint);
                    field(ui, "Bucket", &mut connection.target.bucket);
                    field(ui, "Région", &mut connection.target.region);
                    field(ui, "URL publique du bucket (facultative)", &mut connection.target.public_base);
                    secret_field(ui, "Access Key ID", &mut connection.keys.id);
                    secret_field(ui, "Secret Access Key", &mut connection.keys.secret);
                    secret_field(ui, "Jeton de session (facultatif)", &mut connection.keys.token);
                    let mut apply = false;
                    let mut cancel = false;
                    ui.horizontal(|ui| {
                        apply = ui.button("Appliquer").clicked();
                        cancel = ui.button("Annuler").clicked();
                    });
                    if apply {
                        let name = connection.target.name.trim();
                        let result = if name.is_empty() {
                            Err(io::Error::other("Renseignez le nom de la connexion."))
                        } else if self.connections.iter().enumerate().any(|(i, other)| {
                            Some(i) != *index && other.target.name.eq_ignore_ascii_case(name)
                        }) {
                            Err(io::Error::other("Ce nom de connexion est déjà utilisé."))
                        } else {
                            validate_connection(connection)
                        };
                        match result {
                            Ok(()) => {
                                connection.target.name = name.to_owned();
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
                            }
                            Err(error) => self.connection_error = Some(error.to_string()),
                        }
                    } else if cancel {
                        self.connection_draft = None;
                        self.connection_error = None;
                    }
                    if let Some(error) = &self.connection_error { ui.label(error); }
                } else {
                    self.connection_selector(ui, "manage-s3-connection");
                    ui.horizontal(|ui| {
                        if ui.button("Nouvelle connexion").clicked() {
                            self.connection_draft = Some((None, S3Connection::default()));
                        }
                        if let Some(index) = self.selected_connection {
                            if ui.button("Modifier").clicked() {
                                self.connection_draft = Some((Some(index), self.connections[index].clone()));
                            }
                            if ui.button("Supprimer…").clicked() { self.confirm_delete_connection = Some(index); }
                        }
                    });
                    ui.separator();
                    ui.label("Les changements restent en mémoire jusqu’à l’enregistrement de la configuration.");
                    if ui.add_enabled(self.config_path.is_some() && !self.config_blocked,
                        egui::Button::new("Enregistrer la configuration")).clicked() {
                        self.save_configuration();
                    }
                    if let Some(status) = &self.config_status { ui.label(status); }
                }
            });
        });
        if !open {
            self.manage_connections = false;
            self.connection_draft = None;
            self.confirm_delete_connection = None;
            self.connection_error = None;
        }
    }

    fn restore(&mut self, ui: &mut egui::Ui) {
        ui.heading("Restaurer un dossier");
        field(
            ui,
            "URL HTTPS du manifeste",
            &mut self.settings.manifest_url,
        );
        directory_field(
            ui,
            "Nouveau dossier de destination",
            &mut self.settings.destination,
            true,
        );
        if ui.button("Restaurer / reprendre").clicked() {
            self.launch(ui.ctx(), false);
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        self.connection_window(ctx);
        egui::TopBottomPanel::top("navigation").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.page, Page::Export, "Exporter");
                ui.selectable_value(&mut self.page, Page::Restore, "Restaurer");
                ui.selectable_value(&mut self.page, Page::Transfers, "Transferts");
            });
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_enabled_ui(self.receiver.is_none(), |ui| match self.page {
                    Page::Export => self.export(ui),
                    Page::Restore => self.restore(ui),
                    Page::Transfers => {
                        ui.heading("Transferts");
                    }
                });
                ui.separator();
                if ui.add_enabled(
                    self.receiver.is_none() && !self.manage_connections && self.config_path.is_some() && !self.config_blocked,
                    egui::Button::new("Enregistrer la configuration"),
                ).clicked() {
                    self.save_configuration();
                }
                if let Some(status) = &self.config_status {
                    ui.label(status);
                }
                if self.receiver.is_some() {
                    ui.spinner();
                }
                if !self.message.is_empty() {
                    ui.label(&self.message);
                } else if self.page == Page::Transfers {
                    ui.label("Aucun transfert en cours.");
                }
                if self.receiver.is_some() {
                    if let Some(control) = &self.restore_control {
                        ctx.request_repaint_after(Duration::from_millis(250));
                        let state = control.state();
                        if let Some(mean) = &mut self.mean {
                            mean.set_paused(state == RestoreState::Paused, Instant::now());
                        }
                        ui.horizontal(|ui| {
                            match state {
                                RestoreState::Running => {
                                    if ui.button("Pause").clicked() { control.pause(); }
                                }
                                RestoreState::Pausing => { ui.label("Mise en pause…"); }
                                RestoreState::Paused => {
                                    if ui.button("Reprendre").clicked() {
                                        control.resume();
                                        if let Some(mean) = &mut self.mean {
                                            mean.set_paused(false, Instant::now());
                                        }
                                    }
                                }
                                RestoreState::Cancelling => { ui.label("Annulation en cours…"); }
                                RestoreState::Publishing => { ui.label("Publication locale…"); }
                            }
                            if matches!(state, RestoreState::Running | RestoreState::Pausing | RestoreState::Paused)
                                && ui.button("Annuler et supprimer…").clicked()
                            {
                                self.confirm_restore_cancel = true;
                            }
                        });
                        if self.confirm_restore_cancel
                            && !matches!(state, RestoreState::Publishing | RestoreState::Cancelling)
                        {
                            egui::Window::new("Annuler la restauration ?")
                                .collapsible(false)
                                .resizable(false)
                                .show(ctx, |ui| {
                                    ui.label("Les données partielles et le journal de cette restauration seront supprimés.");
                                    ui.horizontal(|ui| {
                                        if ui.button("Conserver la restauration").clicked() {
                                            self.confirm_restore_cancel = false;
                                        }
                                        if ui.button("Confirmer l’annulation et la suppression").clicked() {
                                            control.cancel();
                                            self.confirm_restore_cancel = false;
                                        }
                                    });
                                });
                        }
                    }
                    if let Some((files, bytes)) = self.indexed {
                        let size = if bytes >= 1_000_000_000 {
                            format!("{:.2} GB", bytes as f64 / 1e9)
                        } else {
                            format!("{:.2} MB", bytes as f64 / 1e6)
                        };
                        ui.label(format!("{files} fichiers recensés · {size}"));
                    }
                    if let Some(bytes) = self.restore_written {
                        ui.label(format!("{:.2} MB logiques écrits", bytes as f64 / 1e6));
                    }
                    if let Some((done, total, unit)) = self.progress {
                        let fraction = if total == 0 {
                            1.0
                        } else {
                            done as f32 / total as f32
                        };
                        ui.add(
                            egui::ProgressBar::new(fraction)
                                .text(format!("{done}/{total} {unit} · {:.1} %", fraction * 100.0)),
                        );
                    }
                }
                if let Some(mean) = &self.mean {
                    let seconds = mean.elapsed(Instant::now()).as_secs_f64();
                    let rate = |bytes: u64| if seconds > 0.0 { bytes as f64 / seconds / 1e6 } else { 0.0 };
                    ui.label(format!("Débit moyen utile · {:.1} Mo/s", rate(mean.useful)));
                    if self.restore_control.is_none() {
                        ui.label(format!("Débit moyen réseau (données PUT) · {:.1} Mo/s", rate(mean.wire)));
                        let size = |bytes: u64| {
                            let (divisor, unit) = if bytes >= 1_000_000_000 {
                                (1e9, "Go")
                            } else {
                                (1e6, "Mo")
                            };
                            let value = format!("{:.2}", bytes as f64 / divisor).replace('.', ",");
                            format!("{value} {unit}")
                        };
                        let mut summary = format!(
                            "{} envoyés cette session sur {} d’origine",
                            size(mean.wire),
                            size(mean.useful),
                        );
                        if mean.useful != 0 {
                            let savings = (1.0 - mean.wire as f64 / mean.useful as f64) * 100.0;
                            summary.push_str(&format!(" · {savings:.0} % économisés"));
                        }
                        ui.label(summary).on_hover_text(
                            "Corps des PUT de blocs confirmés cette session et taille originale de ces mêmes blocs. Les blocs déjà présents, les autres requêtes et les en-têtes sont exclus.",
                        );
                    }
                    if mean.finished.is_none() && mean.pause_started.is_none() {
                        ctx.request_repaint_after(Duration::from_millis(250));
                    }
                }
                if let Some((url, verified)) = &self.link {
                    let label = if *verified {
                        "Copier le lien"
                    } else {
                        "Copier l’URL non vérifiée"
                    };
                    if ui.button(label).clicked() {
                        ctx.copy_text(url.clone());
                    }
                }
            });
        });
    }
}

fn field(ui: &mut egui::Ui, title: &str, value: &mut String) {
    let label = ui.label(title);
    ui.add(egui::TextEdit::singleline(value).desired_width(f32::INFINITY))
        .labelled_by(label.id);
    ui.add_space(4.0);
}

fn secret_field(ui: &mut egui::Ui, title: &str, value: &mut String) {
    let label = ui.label(title);
    ui.add(
        egui::TextEdit::singleline(value)
            .password(true)
            .desired_width(f32::INFINITY),
    )
    .labelled_by(label.id);
    ui.add_space(4.0);
}

fn directory_field(ui: &mut egui::Ui, title: &str, value: &mut String, parent: bool) {
    field(ui, title, value);
    let button = if parent {
        "Choisir le dossier parent…"
    } else {
        "Choisir le dossier…"
    };
    if ui.button(button).clicked() {
        if let Some(folder) = folder_picker::select(parent) {
            *value = if parent {
                folder.join("NetworkRepacker-restaure")
            } else {
                folder
            }
            .to_string_lossy()
            .into_owned();
        }
    }
    ui.add_space(4.0);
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
                .with_inner_size([640.0, 575.0])
                .with_min_inner_size([440.0, 290.0]),
            ..Default::default()
        },
        Box::new(|cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::light());
            Ok(Box::new(App::new(s3_config::beside_executable())))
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
