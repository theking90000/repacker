#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod folder_picker;

use std::{
    cell::Cell,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use aws_config::profile::ProfileFileCredentialsProvider;
use aws_credential_types::provider::ProvideCredentials;
use eframe::egui;
use network_repacker::{
    DEFAULT_BLOCK_SIZE,
    transport::{
        RestoreControl, RestorePreparation, RestoreState, S3Upload, restore_https_with_phases,
        verify_public_access,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Default, PartialEq)]
enum Page {
    #[default]
    Export,
    Restore,
    Transfers,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    source: String,
    profile: String,
    endpoint: String,
    bucket: String,
    region: String,
    prefix: String,
    public_base: String,
    manifest_url: String,
    destination: String,
    generation: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            source: String::new(),
            profile: "default".into(),
            endpoint: String::new(),
            bucket: String::new(),
            region: "us-east-1".into(),
            prefix: String::new(),
            public_base: String::new(),
            manifest_url: String::new(),
            destination: String::new(),
            generation: 0,
        }
    }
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
    root: PathBuf,
    settings: Settings,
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
    fn new(root: PathBuf) -> Self {
        let settings = fs::read(root.join("settings.json"))
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        Self {
            page: Page::default(),
            root,
            settings,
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

    fn launch(&mut self, ctx: &egui::Context, export: bool) {
        let settings = self.settings.clone();
        let root = self.root.clone();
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
            "Préparation de l’export…"
        } else {
            "Lecture du manifeste…"
        }
        .into();
        thread::spawn(move || {
            let report = |event| {
                let _ = sender.send(event);
                ctx.request_repaint();
            };
            let task = || -> io::Result<Event> {
                check_urls(&settings)?;
                save_settings(&root, &settings)?;
                if export {
                    export_folder(&root, &settings, &sender, &ctx)
                } else {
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
                }) => {
                    self.message = match &access_error {
                        Some(error) => {
                            format!("Export enregistré. Accès public non vérifié ({error}).\n{key}")
                        }
                        None => format!("Export terminé. Accès public vérifié.\n{key}"),
                    };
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
        directory_field(ui, "Dossier source", &mut self.settings.source, false);
        field(ui, "Nom du profil AWS local", &mut self.settings.profile);
        field(ui, "Endpoint S3 (HTTPS)", &mut self.settings.endpoint);
        field(ui, "Bucket", &mut self.settings.bucket);
        field(ui, "Région", &mut self.settings.region);
        field(ui, "Préfixe S3 (facultatif)", &mut self.settings.prefix);
        field(
            ui,
            "URL publique de base du bucket (facultatif)",
            &mut self.settings.public_base,
        );
        ui.horizontal(|ui| {
            if ui.button("Exporter / reprendre").clicked() {
                self.launch(ui.ctx(), true);
            }
            if ui.button("Nouvel export").clicked() {
                self.settings.generation = self.settings.generation.wrapping_add(1);
                self.launch(ui.ctx(), true);
            }
        });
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

fn save_settings(root: &Path, settings: &Settings) -> io::Result<()> {
    fs::create_dir_all(root)?;
    let mut temp = tempfile::NamedTempFile::new_in(root)?;
    temp.write_all(&serde_json::to_vec(settings)?)?;
    temp.as_file().sync_all()?;
    temp.persist(root.join("settings.json"))
        .map_err(|error| error.error)?;
    Ok(())
}

fn export_folder(
    root: &Path,
    s: &Settings,
    sender: &Sender<Event>,
    ctx: &egui::Context,
) -> io::Result<Event> {
    let endpoint = s.endpoint.trim();
    let bucket = s.bucket.trim();
    let source = s.source.trim();
    let prefix = s.prefix.trim();
    let profile = s.profile.trim();
    let region = s.region.trim();
    if [endpoint, bucket, source, profile, region]
        .iter()
        .any(|value| value.is_empty())
    {
        return Err(io::Error::other(
            "Renseignez le dossier, le profil, l’endpoint, le bucket et la région.",
        ));
    }
    let public = if s.public_base.trim().is_empty() {
        format!("{}/{bucket}", endpoint.trim_end_matches('/'))
    } else {
        s.public_base.trim().trim_end_matches('/').to_owned()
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
    let runtime = tokio::runtime::Runtime::new()?;
    let provider = ProfileFileCredentialsProvider::builder()
        .profile_name(profile)
        .build();
    let credentials = runtime
        .block_on(provider.provide_credentials())
        .map_err(|_| io::Error::other("Impossible de charger le profil AWS local indiqué."))?;
    drop(runtime);
    let upload = S3Upload::new(endpoint, bucket, region, credentials)?;
    let session_key = serde_json::to_vec(&(
        source,
        profile,
        endpoint,
        bucket,
        region,
        prefix,
        s.generation,
    ))?;
    let sessions = root.join("exports");
    fs::create_dir_all(&sessions)?;
    let session = sessions.join(format!("{:x}", Sha256::digest(&session_key)));
    let status = |message: String| {
        let _ = sender.send(Event::Status(message));
        ctx.request_repaint();
    };
    status("Indexation du dossier avant l’envoi…".into());
    let mut last_update = Instant::now();
    let key = upload.upload_resumable_with_byte_progress(
        Path::new(source),
        prefix,
        DEFAULT_BLOCK_SIZE,
        &session,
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
    })
}

fn main() -> eframe::Result {
    let root = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default()
        .join("NetworkRepacker");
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
            Ok(Box::new(App::new(root)))
        }),
    )
}

fn check_urls(settings: &Settings) -> io::Result<()> {
    for value in [
        &settings.endpoint,
        &settings.public_base,
        &settings.manifest_url,
    ] {
        if value.trim().is_empty() {
            continue;
        }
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
    #[ignore = "Requires an authorized S3 profile, endpoint and bucket"]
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
        let state = temp.path().join("application");
        let mut app = App::new(state.clone());
        app.settings.source = src.to_string_lossy().into_owned();
        app.settings.destination = dst.to_string_lossy().into_owned();
        app.settings.profile = setting("PROFILE")?;
        app.settings.endpoint = setting("ENDPOINT")?;
        app.settings.bucket = setting("BUCKET")?;
        app.settings.region = setting("REGION")?;
        app.settings.prefix = "networkrepacker-test".into();
        run(&mut app, true)?;
        eprintln!("{}", app.message);
        let (url, verified) = app
            .link
            .take()
            .ok_or_else(|| io::Error::other("Lien absent"))?;
        eprintln!("Lien de smoke : {url}. Vérification publique : {verified}.");
        let mut relaunched = App::new(state);
        assert_eq!(relaunched.settings.profile, app.settings.profile);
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
