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
fn minimum_window_keeps_both_screens_reachable() {
    let harness = Harness::builder()
        .with_size(eframe::egui::vec2(900.0, 620.0))
        .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), DesktopApp::default());

    harness.get_by_role_and_label(Role::Button, "Dashboard");
    harness.get_by_role_and_label(Role::Button, "Saúde");
}

#[test]
fn main_content_fits_initial_and_minimum_widths() {
    for width in [900.0, 1160.0] {
        let harness = Harness::builder()
            .with_size(eframe::egui::vec2(width, 760.0))
            .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), DesktopApp::default());

        let rightmost = harness
            .query_all_by_role(Role::GenericContainer)
            .filter(|node| node.accesskit_node().bounding_box().is_some())
            .map(|node| node.rect().right())
            .fold(0.0_f32, f32::max);
        assert!(rightmost <= width, "content overflows the {width}px window");
    }
}
