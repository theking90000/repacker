#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use eframe::egui;

#[derive(Default, PartialEq)]
enum Page {
    #[default]
    Export,
    Restore,
    Transfers,
}

#[derive(Default)]
struct NetworkRepacker {
    page: Page,
    source: String,
    prefix: String,
    manifest_url: String,
    destination: String,
}

impl eframe::App for NetworkRepacker {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::TopBottomPanel::top("navigation").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.page, Page::Export, "Exporter");
                ui.selectable_value(&mut self.page, Page::Restore, "Restaurer");
                ui.selectable_value(&mut self.page, Page::Transfers, "Transferts");
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.page {
            Page::Export => {
                ui.heading("Exporter un dossier");
                ui.label("L’envoi et les profils S3 seront disponibles dans une prochaine passe.");
                path_field(ui, "Dossier source", &mut self.source);
                path_field(ui, "Préfixe S3", &mut self.prefix);
                ui.add_enabled(false, egui::Button::new("Uploader"));
            }
            Page::Restore => {
                ui.heading("Restaurer un dossier");
                ui.label("Le téléchargement et la restauration seront disponibles dans une prochaine passe.");
                path_field(ui, "URL HTTPS du manifeste", &mut self.manifest_url);
                path_field(ui, "Dossier de destination", &mut self.destination);
                ui.add_enabled(false, egui::Button::new("Restaurer"));
            }
            Page::Transfers => {
                ui.heading("Transferts");
                ui.label("Le suivi et la reprise des transferts restent à implémenter.");
            }
        });
    }
}

fn path_field(ui: &mut egui::Ui, label: &str, value: &mut String) {
    ui.add_space(8.0);
    let label = ui.label(label);
    ui.add(egui::TextEdit::singleline(value).desired_width(f32::INFINITY))
        .labelled_by(label.id);
    ui.add_space(4.0);
}

fn main() -> eframe::Result {
    eframe::run_native(
        "NetworkRepacker",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([640.0, 380.0])
                .with_min_inner_size([440.0, 290.0]),
            ..Default::default()
        },
        Box::new(|cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::light());
            Ok(Box::new(NetworkRepacker::default()))
        }),
    )
}
