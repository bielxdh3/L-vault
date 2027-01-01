//! Content search inside the photos screen; it only reads the existing index through the CLI.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{self, WidgetInfo, accesskit::Role};

use super::{DashboardError, Reader, announced, excerpt, heading, message_card};
use crate::semantic::{self, SearchData, SearchHit, SearchIndex};

const MAX_QUERY_CHARS: usize = 4096;

type Runner = Arc<dyn Fn(&Path, &Path, &str) -> Result<SearchData, String> + Send + Sync>;

pub(super) struct SearchView {
    pub(super) open: bool,
    pub(super) query: String,
    pub(super) data: Option<SearchData>,
    pub(super) failed: bool,
    pub(super) read: Reader<SearchData>,
    pub(super) runner: Runner,
    focus_query: bool,
}

impl Default for SearchView {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            data: None,
            failed: false,
            read: Reader::new("lvault-content-search"),
            runner: Arc::new(semantic::read_search),
            focus_query: false,
        }
    }
}

impl SearchView {
    pub(super) fn begin(&mut self) {
        self.open = true;
        self.focus_query = true;
    }

    pub(super) fn forget(&mut self) {
        self.open = false;
        self.query.clear();
        self.data = None;
        self.failed = false;
        self.focus_query = false;
        self.read = Reader::new(self.read.name);
    }

    pub(super) fn poll(&mut self, context: &egui::Context) {
        let Some(result) = self.read.poll(context) else {
            return;
        };
        match result {
            Ok(data) => {
                self.data = Some(data);
                self.failed = false;
            }
            Err(_) => {
                self.data = None;
                self.failed = true;
            }
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        root: Option<&Path>,
        program: fn() -> Option<PathBuf>,
    ) {
        let mut back = false;
        ui.horizontal(|ui| {
            back = ui.button("Voltar para fotos").clicked();
        });
        if back {
            self.open = false;
            return;
        }
        heading(ui, "Busca no conteúdo");
        ui.add_space(8.0);
        let Some(root) = root else {
            message_card(
                ui,
                "Nenhum cofre aberto",
                "Abra um cofre para buscar no conteúdo.",
            );
            return;
        };

        let focus = std::mem::take(&mut self.focus_query);
        let busy = self.read.pending();
        let mut submitted = false;
        ui.horizontal(|ui| {
            let label = ui.label("Termo");
            let response = ui
                .add_sized(
                    [320.0, ui.spacing().interact_size.y],
                    egui::TextEdit::singleline(&mut self.query).hint_text("Palavra ou frase"),
                )
                .labelled_by(label.id);
            if focus {
                response.request_focus();
            }
            let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if enter {
                self.focus_query = true;
                ui.ctx().request_repaint();
            }
            submitted |= enter;
            let query = self.query.trim();
            let ready = !query.is_empty() && query.chars().count() <= MAX_QUERY_CHARS && !busy;
            submitted |= ui.add_enabled(ready, egui::Button::new("Buscar")).clicked();
        });
        ui.add_space(8.0);

        let query = self.query.trim().to_owned();
        let too_long = query.chars().count() > MAX_QUERY_CHARS;
        if too_long {
            announced(ui, "A busca aceita até 4096 caracteres.");
        }
        if submitted && !too_long && !query.is_empty() {
            self.data = None;
            self.failed = false;
            let runner = self.runner.clone();
            let program = program();
            let root = root.to_path_buf();
            self.read.start(move || {
                let program = program.ok_or(DashboardError::RootUnavailable)?;
                runner(&program, &root, &query).map_err(|_| DashboardError::IndexUnreadable)
            });
            if !self.read.pending() {
                self.failed = true;
            }
        }

        if self.read.pending() {
            announced(ui, "Buscando no conteúdo…");
            ui.spinner();
            return;
        }
        if self.failed {
            message_card(
                ui,
                "Busca indisponível",
                "Não foi possível buscar no conteúdo do cofre.",
            );
            return;
        }
        let Some(data) = &self.data else {
            return;
        };
        match data.index {
            SearchIndex::Disabled => {
                message_card(
                    ui,
                    "Busca desativada",
                    "Ative a indexação de texto na Configuração e use Atualizar o índice de \
                     busca na Manutenção.",
                );
                return;
            }
            SearchIndex::Missing => {
                message_card(
                    ui,
                    "Busca não preparada",
                    "Use Atualizar o índice de busca na Manutenção.",
                );
                return;
            }
            SearchIndex::Unavailable => {
                message_card(
                    ui,
                    "Busca indisponível",
                    "Não foi possível ler o índice de busca. Use Atualizar o índice de busca na \
                     Manutenção.",
                );
                return;
            }
            SearchIndex::Ready => {}
        }
        if data.hits.is_empty() {
            ui.label("Nenhum resultado.");
            return;
        }
        egui::ScrollArea::vertical()
            .id_salt("content-search-results")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for hit in &data.hits {
                    result_row(ui, hit);
                }
            });
    }
}

fn result_row(ui: &mut egui::Ui, hit: &SearchHit) {
    let row = egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.vertical(|ui| {
            let title = ui.add(
                egui::Label::new(egui::RichText::new(&hit.title).strong())
                    .sense(egui::Sense::focusable_noninteractive()),
            );
            title.widget_info(|| WidgetInfo::labeled(Role::Label, true, &hit.title));
            let snippet = preview(&hit.text);
            let line = if hit.title == hit.kind {
                snippet
            } else {
                format!("{} · {}", hit.kind, snippet)
            };
            ui.label(line);
            title
        })
        .inner
    });
    if row.inner.gained_focus() {
        row.response.scroll_to_me(None);
    }
    if row.inner.has_focus() {
        ui.painter().rect_stroke(
            row.response.rect,
            ui.visuals().widgets.noninteractive.corner_radius,
            ui.visuals().selection.stroke,
            egui::StrokeKind::Inside,
        );
    }
    ui.add_space(4.0);
}

fn preview(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    excerpt(&joined)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use egui_kittest::{
        Harness,
        kittest::{NodeT as _, Queryable as _},
    };

    use super::super::{DesktopApp, Screen};
    use super::*;

    type Calls = Arc<Mutex<Vec<(PathBuf, PathBuf, String)>>>;

    fn fixture() -> SearchData {
        semantic::parse_search_payload(
            r#"{"status":"results","index_status":"ready","results":[
                {"source_ref":"file:17","text":"A domestic feline rests near the window.","metadata":{"filename":"notes.txt"}},
                {"source_ref":"gmail:abc","text":"Assunto do e-mail","metadata":{"subject":"Fatura de março"}}
            ]}"#,
        )
        .expect("synthetic search answer")
    }

    fn app(calls: Calls) -> DesktopApp {
        let seen = calls;
        let mut app = DesktopApp {
            screen: Screen::Photos,
            dashboard_root: Some(PathBuf::from("C:/synthetic-vault")),
            program: || Some(PathBuf::from("synthetic-localvault")),
            ..DesktopApp::default()
        };
        app.search.runner = Arc::new(move |program, root, query| {
            seen.lock().expect("calls").push((
                program.to_owned(),
                root.to_owned(),
                query.to_owned(),
            ));
            Ok(fixture())
        });
        app
    }

    fn harness(app: DesktopApp) -> Harness<'static, DesktopApp> {
        Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app)
    }

    fn press(harness: &mut Harness<'_, DesktopApp>, label: &str) {
        harness.get_by_role_and_label(Role::Button, label).click();
        harness.step();
        harness.step();
    }

    fn wait(harness: &mut Harness<'_, DesktopApp>, done: impl Fn(&DesktopApp) -> bool) {
        for _ in 0..500 {
            harness.step();
            if done(harness.state()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the search was not published");
    }

    #[test]
    fn content_search_runs_only_for_a_typed_query_and_lists_plain_results() {
        let calls: Calls = Arc::default();
        let mut harness = harness(app(calls.clone()));
        harness.step();

        press(&mut harness, "Buscar no conteúdo");
        harness.get_by_role_and_label(Role::Heading, "Busca no conteúdo");
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Buscar")
                .accesskit_node()
                .is_disabled()
        );

        harness
            .get_by_role_and_label(Role::TextInput, "Termo")
            .focus();
        harness.step();
        harness
            .get_by_role_and_label(Role::TextInput, "Termo")
            .type_text("gato");
        harness.step();
        press(&mut harness, "Buscar");
        wait(&mut harness, |app| !app.search.read.pending());
        harness.step();

        assert_eq!(
            *calls.lock().expect("calls"),
            [(
                PathBuf::from("synthetic-localvault"),
                PathBuf::from("C:/synthetic-vault"),
                "gato".to_owned()
            )]
        );
        harness.get_by_role_and_label(Role::Label, "notes.txt");
        harness.get_by_role_and_label(Role::Label, "Fatura de março");
        harness.get_by_label("Arquivo · A domestic feline rests near the window.");
        assert!(harness.query_by_label_contains("file:17").is_none());
        assert!(harness.query_by_label_contains("gmail:abc").is_none());
    }

    #[test]
    fn an_empty_answer_says_there_are_no_results_and_a_failure_is_shown() {
        let calls: Calls = Arc::default();
        let mut empty = app(calls);
        empty.search.runner = Arc::new(|_, _, _| Ok(SearchData::default()));
        let mut empty_harness = harness(empty);
        empty_harness.state_mut().search.begin();
        empty_harness.state_mut().search.query = "nada".to_owned();
        empty_harness.step();
        press(&mut empty_harness, "Buscar");
        wait(&mut empty_harness, |app| !app.search.read.pending());
        empty_harness.step();
        empty_harness.get_by_label("Nenhum resultado.");

        let calls: Calls = Arc::default();
        let mut failed = app(calls);
        failed.search.runner = Arc::new(|_, _, _| Err("synthetic failure".to_owned()));
        let mut failed_harness = harness(failed);
        failed_harness.state_mut().search.begin();
        failed_harness.state_mut().search.query = "gato".to_owned();
        failed_harness.step();
        press(&mut failed_harness, "Buscar");
        wait(&mut failed_harness, |app| !app.search.read.pending());
        failed_harness.step();
        failed_harness.get_by_role_and_label(Role::Heading, "Busca indisponível");
        failed_harness.get_by_label("Não foi possível buscar no conteúdo do cofre.");
    }

    #[test]
    fn an_unprepared_index_is_not_reported_as_no_results() {
        let cases = [
            (
                SearchIndex::Disabled,
                "Busca desativada",
                "Ative a indexação de texto na Configuração e use Atualizar o índice de busca na Manutenção.",
            ),
            (
                SearchIndex::Missing,
                "Busca não preparada",
                "Use Atualizar o índice de busca na Manutenção.",
            ),
            (
                SearchIndex::Unavailable,
                "Busca indisponível",
                "Não foi possível ler o índice de busca. Use Atualizar o índice de busca na Manutenção.",
            ),
        ];
        for (index, title, guidance) in cases {
            let calls: Calls = Arc::default();
            let mut app = app(calls);
            app.search.runner = Arc::new(move |_, _, _| {
                Ok(SearchData {
                    hits: Vec::new(),
                    index,
                })
            });
            let mut harness = harness(app);
            harness.state_mut().search.begin();
            harness.state_mut().search.query = "gato".to_owned();
            harness.step();
            press(&mut harness, "Buscar");
            wait(&mut harness, |app| !app.search.read.pending());
            harness.step();
            harness.get_by_role_and_label(Role::Heading, title);
            harness.get_by_label(guidance);
            assert!(harness.query_by_label("Nenhum resultado.").is_none());
        }
    }

    #[test]
    fn submitting_with_enter_keeps_focus_in_the_query_field() {
        let calls: Calls = Arc::default();
        let mut harness = harness(app(calls.clone()));
        harness.step();
        press(&mut harness, "Buscar no conteúdo");
        harness
            .get_by_role_and_label(Role::TextInput, "Termo")
            .focus();
        harness.step();
        harness
            .get_by_role_and_label(Role::TextInput, "Termo")
            .type_text("gato");
        harness.step();
        harness.key_press(egui::Key::Enter);
        harness.step();
        wait(&mut harness, |app| !app.search.read.pending());
        harness.step();
        harness.step();
        assert!(
            harness
                .get_by_role_and_label(Role::TextInput, "Termo")
                .is_focused()
        );
        assert_eq!(calls.lock().expect("calls").len(), 1);
    }

    #[test]
    fn a_search_in_progress_has_a_status_and_returns_to_the_gallery() {
        let calls: Calls = Arc::default();
        let mut app = app(calls);
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Arc::new(Mutex::new(held));
        let waiting = held.clone();
        app.search.runner = Arc::new(move |_, _, _| {
            let _ = waiting.lock().expect("held").recv();
            Ok(fixture())
        });
        let mut harness = harness(app);
        harness.state_mut().search.begin();
        harness.state_mut().search.query = "gato".to_owned();
        harness.step();
        press(&mut harness, "Buscar");
        harness.get_by_role_and_label(Role::Status, "Buscando no conteúdo…");
        release.send(()).expect("release the search");
        wait(&mut harness, |app| !app.search.read.pending());
        harness.step();

        press(&mut harness, "Voltar para fotos");
        harness.step();
        harness.get_by_role_and_label(Role::Heading, "Fotos e vídeos");
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Buscar no conteúdo")
                .is_focused()
        );
    }

    #[test]
    fn another_vault_closes_the_search_and_clears_its_query() {
        let calls: Calls = Arc::default();
        let mut app = app(calls);
        app.search.open = true;
        app.search.query = "antigo".to_owned();
        app.search.data = Some(fixture());

        app.load_root(PathBuf::from("C:/another-synthetic-vault"));

        assert!(!app.search.open);
        assert!(app.search.query.is_empty());
        assert!(app.search.data.is_none());
    }

    #[test]
    fn semantic_search_has_a_1280_pixel_render() {
        for (theme, shade) in [(egui::Theme::Dark, "dark"), (egui::Theme::Light, "light")] {
            for (width, height) in [(1280_u16, 800_u16), (900, 620)] {
                let calls: Calls = Arc::default();
                let mut app = app(calls);
                app.search.open = true;
                app.search.query = "gato".to_owned();
                app.search.data = Some(fixture());
                let mut harness = Harness::builder()
                    .with_size(egui::vec2(f32::from(width), f32::from(height)))
                    .with_theme(theme)
                    .build_ui_state(
                        |ui, app: &mut DesktopApp| {
                            egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                        },
                        app,
                    );
                harness.step();
                harness.get_by_role_and_label(Role::Heading, "Busca no conteúdo");
                harness.get_by_role_and_label(Role::Label, "notes.txt");
                let nav = harness.get_by_role_and_label(Role::Button, "Configuração");
                assert!(nav.rect().bottom() <= f32::from(height), "{:?}", nav.rect());
                let image = harness.render().expect("render the content search");
                assert_eq!(image.dimensions(), (width.into(), height.into()));
                let name = format!("semantic-search-{shade}-{width}x{height}.png");
                if let Some(path) = super::super::tests::evidence_path(&name) {
                    image.save(path).expect("save desktop screenshot evidence");
                }
            }
        }
    }

    #[test]
    fn each_semantic_search_state_has_a_1280_pixel_render() {
        for (theme, shade) in [(egui::Theme::Dark, "dark"), (egui::Theme::Light, "light")] {
            for (width, height) in [(1280_u16, 800_u16), (900, 620)] {
                for state in ["empty", "error", "disabled", "missing", "unavailable"] {
                    let calls: Calls = Arc::default();
                    let mut app = app(calls);
                    app.search.open = true;
                    app.search.query = "gato".to_owned();
                    if state == "empty" {
                        app.search.data = Some(SearchData::default());
                    } else if state == "error" {
                        app.search.failed = true;
                    } else {
                        let index = match state {
                            "disabled" => SearchIndex::Disabled,
                            "missing" => SearchIndex::Missing,
                            _ => SearchIndex::Unavailable,
                        };
                        app.search.data = Some(SearchData {
                            hits: Vec::new(),
                            index,
                        });
                    }
                    let mut harness = Harness::builder()
                        .with_size(egui::vec2(f32::from(width), f32::from(height)))
                        .with_theme(theme)
                        .build_ui_state(
                            |ui, app: &mut DesktopApp| {
                                egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                            },
                            app,
                        );
                    harness.step();
                    harness.get_by_role_and_label(Role::Heading, "Busca no conteúdo");
                    let image = harness.render().expect("render a content search state");
                    assert_eq!(image.dimensions(), (width.into(), height.into()));
                    let name = format!("semantic-search-{state}-{shade}-{width}x{height}.png");
                    if let Some(path) = super::super::tests::evidence_path(&name) {
                        image.save(path).expect("save desktop screenshot evidence");
                    }
                }
            }
        }
    }
}
