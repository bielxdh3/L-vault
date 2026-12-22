use eframe::NativeOptions;
use eframe::egui::ViewportBuilder;
use lvault_desktop::DesktopApp;

fn main() -> eframe::Result {
    let options = NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("L-Vault")
            .with_inner_size([1160.0, 760.0])
            .with_min_inner_size([900.0, 620.0]),
        ..Default::default()
    };

    eframe::run_native(
        "L-Vault",
        options,
        Box::new(|_context| Ok(Box::new(DesktopApp::from_environment()))),
    )
}
