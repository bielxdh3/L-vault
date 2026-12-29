use eframe::egui::accesskit::Role;
use egui_kittest::{Harness, kittest::NodeT as _, kittest::Queryable as _};
use lvault_desktop::{DesktopApp, Screen};

#[test]
fn dashboard_starts_with_an_unloaded_state() {
    let harness =
        Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), DesktopApp::default());

    assert_eq!(harness.state().screen(), Screen::Dashboard);
    harness.get_by_role_and_label(Role::Heading, "Visão geral");
    harness.get_by_role_and_label(Role::Label, "Nenhum dado de cofre está carregado.");
}

#[test]
fn dashboard_exposes_a_named_open_vault_action() {
    let harness =
        Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), DesktopApp::default());

    harness.get_by_role_and_label(Role::Button, "Abrir cofre");
}

#[test]
fn dashboard_open_action_is_keyboard_reachable() {
    let mut harness =
        Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), DesktopApp::default());

    for label in [
        "Dashboard",
        "Saúde",
        "Backups",
        "Gmail",
        "Linha do tempo",
        "Fotos e vídeos",
        "Relatórios",
        "Restaurar",
        "Réplica",
        "Clone de dados",
        "Manutenção",
        "Configuração",
        "Abrir cofre",
    ] {
        harness.key_press(eframe::egui::Key::Tab);
        harness.run();
        assert!(
            harness
                .get_by_role_and_label(Role::Button, label)
                .is_focused(),
            "{label} should be reachable in visual tab order"
        );
    }
}

#[test]
fn health_navigation_switches_from_dashboard() {
    let mut harness =
        Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), DesktopApp::default());

    harness.key_press(eframe::egui::Key::Tab);
    harness.run();
    assert!(
        harness
            .get_by_role_and_label(Role::Button, "Dashboard")
            .is_focused()
    );

    harness.key_press(eframe::egui::Key::Tab);
    harness.run();
    assert!(
        harness
            .get_by_role_and_label(Role::Button, "Saúde")
            .is_focused()
    );

    harness.key_press(eframe::egui::Key::Space);
    harness.run();

    assert_eq!(harness.state().screen(), Screen::Health);
    harness.get_by_role_and_label(Role::Heading, "Saúde local");
}

#[test]
fn foundation_does_not_expose_unimplemented_operations() {
    let harness =
        Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), DesktopApp::default());

    assert!(
        harness
            .query_all_by_role_and_label(Role::Button, "Executar backup")
            .next()
            .is_none()
    );
    assert!(
        harness
            .query_all_by_role_and_label(Role::Button, "Restaurar arquivos")
            .next()
            .is_none()
    );
}

#[test]
fn minimum_window_keeps_all_screens_reachable() {
    let harness = Harness::builder()
        .with_size(eframe::egui::vec2(900.0, 620.0))
        .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), DesktopApp::default());

    harness.get_by_role_and_label(Role::Button, "Dashboard");
    harness.get_by_role_and_label(Role::Button, "Saúde");
    harness.get_by_role_and_label(Role::Button, "Linha do tempo");
    harness.get_by_role_and_label(Role::Button, "Backups");
    harness.get_by_role_and_label(Role::Button, "Relatórios");
    harness.get_by_role_and_label(Role::Button, "Configuração");
}

#[test]
fn main_content_fits_initial_and_minimum_widths() {
    for (width, height) in [(900.0, 620.0), (1280.0, 800.0)] {
        let harness = Harness::builder()
            .with_size(eframe::egui::vec2(width, height))
            .build_ui_state(
                |ui, app: &mut DesktopApp| {
                    let viewport_right = ui.max_rect().right();
                    eframe::egui::Frame::central_panel(ui.style()).show(ui, |ui| {
                        app.ui(ui);
                        assert!(
                            ui.min_rect().right() <= viewport_right,
                            "content exceeds the {width}x{height}px central panel"
                        );
                    });
                },
                DesktopApp::default(),
            );

        let rightmost = harness
            .query_all_by_role(Role::GenericContainer)
            .filter(|node| node.accesskit_node().bounding_box().is_some())
            .map(|node| node.rect().right())
            .fold(0.0_f32, f32::max);
        assert!(rightmost <= width, "content overflows the {width}px window");
    }
}

#[test]
fn selected_navigation_text_has_aa_contrast_in_both_themes() {
    for theme in [eframe::egui::Theme::Light, eframe::egui::Theme::Dark] {
        let mut harness = Harness::builder().with_theme(theme).build_ui_state(
            |ui, app: &mut DesktopApp| {
                eframe::egui::Frame::central_panel(ui.style()).show(ui, |ui| {
                    app.ui(ui);
                    let visuals = ui.visuals();
                    let contrast =
                        contrast_ratio(visuals.selection.stroke.color, visuals.selection.bg_fill);
                    assert!(
                        contrast >= 4.5,
                        "selected navigation text contrast is {contrast:.2}:1"
                    );
                });
            },
            DesktopApp::default(),
        );
        harness.run();
    }
}

fn contrast_ratio(foreground: eframe::egui::Color32, background: eframe::egui::Color32) -> f32 {
    fn luminance(color: eframe::egui::Color32) -> f32 {
        fn linear(channel: u8) -> f32 {
            let value = f32::from(channel) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        }

        0.2126 * linear(color.r()) + 0.7152 * linear(color.g()) + 0.0722 * linear(color.b())
    }

    let foreground = luminance(foreground);
    let background = luminance(background);
    (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05)
}
