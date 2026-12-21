use eframe::egui::{self, WidgetInfo, accesskit::Role};

const NAVIGATION_WIDTH: f32 = 224.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Screen {
    Dashboard,
    Health,
}

pub struct DesktopApp {
    screen: Screen,
}

impl Default for DesktopApp {
    fn default() -> Self {
        Self {
            screen: Screen::Dashboard,
        }
    }
}

impl DesktopApp {
    pub fn screen(&self) -> Screen {
        self.screen
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let available = ui.available_size();
        let content_width = (available.x - NAVIGATION_WIDTH - 1.0).max(280.0);

        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(NAVIGATION_WIDTH, available.y),
                egui::Layout::top_down(egui::Align::Min),
                |ui| self.navigation(ui, available.y),
            );

            ui.separator();

            ui.allocate_ui_with_layout(
                egui::vec2(content_width, available.y),
                egui::Layout::top_down(egui::Align::Min),
                |ui| self.content(ui),
            );
        });
    }

    fn navigation(&mut self, ui: &mut egui::Ui, height: f32) {
        ui.set_min_size(egui::vec2(NAVIGATION_WIDTH, height));
        ui.add_space(18.0);
        ui.label(egui::RichText::new("L-Vault").size(24.0).strong());
        ui.label("Cofre local");
        ui.add_space(26.0);
        ui.label(egui::RichText::new("ÁREAS").small().strong());
        ui.add_space(8.0);

        if ui
            .add_sized(
                [NAVIGATION_WIDTH - 28.0, 42.0],
                egui::Button::new("Dashboard").selected(self.screen == Screen::Dashboard),
            )
            .clicked()
        {
            self.screen = Screen::Dashboard;
        }

        if ui
            .add_sized(
                [NAVIGATION_WIDTH - 28.0, 42.0],
                egui::Button::new("Saúde").selected(self.screen == Screen::Health),
            )
            .clicked()
        {
            self.screen = Screen::Health;
        }
    }

    fn content(&self, ui: &mut egui::Ui) {
        ui.add_space(28.0);
        match self.screen {
            Screen::Dashboard => {
                heading(ui, "Visão geral");
                ui.add_space(8.0);
                ui.label("Resumo local do cofre e das atividades recentes.");
            }
            Screen::Health => {
                heading(ui, "Saúde local");
                ui.add_space(8.0);
                ui.label("Integridade, recuperação e espaço disponível.");
            }
        }

        ui.add_space(28.0);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            heading(ui, "Nenhum cofre aberto");
            ui.add_space(6.0);
            ui.label("Nenhum dado de cofre está carregado.");
        });
    }
}

impl eframe::App for DesktopApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Frame::central_panel(ui.style()).show(ui, |ui| DesktopApp::ui(self, ui));
    }
}

fn heading(ui: &mut egui::Ui, text: &'static str) {
    let response = ui.heading(text);
    response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, text));
}
