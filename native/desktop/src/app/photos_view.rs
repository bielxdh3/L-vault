//! The "Fotos e vídeos" screen: filters, a gallery of previews and one item with its metadata.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui::{self, WidgetInfo, accesskit::Role};

use super::{
    DesktopApp, Reader, announced, choice, field, heading, loading_card, message_card, or_else,
    page_bar, reveal_button,
};
use crate::photos::{
    PAGE_SIZE, PhotoData, PhotoItem, PhotoQuery, Preview, SORTS, is_media, read_photos,
    read_preview,
};
use crate::watch::Stamp;

const CARD_WIDTH: f32 = 196.0;
const THUMBNAIL: egui::Vec2 = egui::vec2(180.0, 135.0);
const THUMBNAIL_SIDE: u32 = 240;
const DETAIL_SIDE: u32 = 960;

// `None` while the preview is being read and when there is none.
type Texture = Option<egui::TextureHandle>;

pub(super) struct Photos {
    // `None` with no read pending means the index could not be read.
    pub(super) data: Option<PhotoData>,
    pub(super) read: Reader<PhotoData>,
    pub(super) stamp: Stamp,
    pub(super) failed: bool,
    // The filters in the form, and the ones last applied to the gallery.
    pub(super) draft: PhotoQuery,
    pub(super) query: PhotoQuery,
    // The item asked for; the gallery is shown while there is none.
    pub(super) opened: Option<i64>,
    pub(super) large: Texture,
    // The preview comes with the item it was read for, which may no longer be the one open.
    pub(super) large_read: Reader<(i64, Option<Preview>)>,
    pub(super) thumbnails: HashMap<i64, Texture>,
    // Previews of the page shown, one at a time; dropping it stops the thread behind it.
    pub(super) incoming: Option<Receiver<(i64, Option<Preview>)>>,
    // Hands a photo or video to the application Windows opens it with. The tests replace it.
    pub(super) open: fn(&Path) -> std::io::Result<()>,
    open_failed: bool,
    focus_back: bool,
    // The card to give the keyboard back to.
    return_to: Option<i64>,
}

impl Default for Photos {
    fn default() -> Self {
        Self {
            data: None,
            read: Reader::new("lvault-photos-read"),
            stamp: Stamp::default(),
            failed: false,
            draft: PhotoQuery::default(),
            query: PhotoQuery::default(),
            opened: None,
            large: None,
            large_read: Reader::new("lvault-photo-preview"),
            thumbnails: HashMap::new(),
            incoming: None,
            open: open_with_default,
            open_failed: false,
            focus_back: false,
            return_to: None,
        }
    }
}

impl Photos {
    pub(super) fn close(&mut self) {
        self.opened = None;
        self.large = None;
        self.open_failed = false;
        // The read under way keeps its place, so the next one waits; its result is dropped.
        self.large_read.queued = None;
    }

    // Drops what was read; the filters stay.
    pub(super) fn forget(&mut self) {
        self.close();
        self.data = None;
        self.failed = false;
        self.stamp = Stamp::default();
        self.thumbnails.clear();
        self.incoming = None;
        self.return_to = None;
    }

    // Stops waiting for reads of a vault being left.
    pub(super) fn leave(&mut self) {
        self.read = Reader::new(self.read.name);
        self.large_read = Reader::new(self.large_read.name);
        self.draft = PhotoQuery::default();
        self.query = PhotoQuery::default();
        self.forget();
    }

    fn publish(&mut self, data: PhotoData) {
        let same = self
            .data
            .as_ref()
            .is_some_and(|shown| shown.items == data.items);
        if !same {
            self.thumbnails.clear();
            self.incoming = previews_of(&data.items);
        }
        if self
            .opened
            .is_some_and(|id| !data.items.iter().any(|item| item.id == id))
        {
            self.close();
        }
        self.data = Some(data);
    }

    pub(super) fn poll(&mut self, context: &egui::Context) {
        if let Some(result) = self.read.poll(context) {
            self.failed = result.is_err();
            self.stamp.finish(result.is_ok());
            // A failed refresh, as while a backup writes, keeps the gallery.
            if let Ok(data) = result {
                self.publish(data);
            }
        }
        if let Some(result) = self.large_read.poll(context)
            && let Ok((id, preview)) = result
            && self.opened == Some(id)
        {
            self.large = texture(context, format!("photo-large-{id}"), preview);
        }
        while let Some(incoming) = &self.incoming {
            match incoming.try_recv() {
                Ok((id, preview)) => {
                    let loaded = texture(context, format!("photo-{id}"), preview);
                    self.thumbnails.insert(id, loaded);
                }
                Err(TryRecvError::Disconnected) => self.incoming = None,
                Err(TryRecvError::Empty) => {
                    context.request_repaint_after(Duration::from_millis(100));
                    break;
                }
            }
        }
    }
}

fn texture(context: &egui::Context, name: String, preview: Option<Preview>) -> Texture {
    let preview = preview?;
    let image =
        egui::ColorImage::from_rgba_unmultiplied([preview.width, preview.height], &preview.rgba);
    Some(context.load_texture(name, image, egui::TextureOptions::LINEAR))
}

// `None` when the thread could not be started.
fn previews_of(items: &[PhotoItem]) -> Option<Receiver<(i64, Option<Preview>)>> {
    let files: Vec<(i64, PathBuf)> = items
        .iter()
        .filter_map(|item| Some((item.id, item.file.clone()?)))
        .collect();
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("lvault-thumbnails".to_owned())
        .spawn(move || {
            for (id, file) in files {
                if sender
                    .send((id, read_preview(&file, THUMBNAIL_SIDE)))
                    .is_err()
                {
                    return;
                }
            }
        })
        .ok()
        .map(|_| receiver)
}

// Only photo and video names reach this; the path is one argument of the system's file manager.
#[cfg(windows)]
fn open_with_default(path: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt as _;

    let windows = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|folder| folder.is_absolute())
        .ok_or(std::io::ErrorKind::NotFound)?;
    // A Windows file name cannot hold a quote, so the quoting cannot be broken out of.
    std::process::Command::new(windows.join("explorer.exe"))
        .raw_arg(format!("\"{}\"", path.display()))
        .spawn()
        .map(drop)
}

#[cfg(not(windows))]
fn open_with_default(_: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

impl DesktopApp {
    pub(super) fn photos_loading(&self) -> bool {
        self.photos.data.is_none() && !self.photos.failed && self.photos.read.pending()
    }

    pub(super) fn load_photos(&mut self) {
        if let Some(root) = self.dashboard_root.clone() {
            let query = self.photos.query.clone();
            let read = self
                .photos
                .stamp
                .before(&self.watch, &root, move |root| read_photos(root, &query));
            self.photos.read.start(read);
        }
    }

    pub(super) fn photos_content(&mut self, ui: &mut egui::Ui) {
        self.header(
            ui,
            "Fotos e vídeos",
            "Mídias guardadas no cofre. Somente leitura.",
        );
        if self.photos.opened.is_some() {
            self.photo_content(ui);
            return;
        }
        let loading = self.photos_loading();
        if self.photos.data.is_none() && self.dashboard_root.is_none() {
            message_card(
                ui,
                "Nenhum cofre aberto",
                "Abra um cofre para ver as fotos e os vídeos.",
            );
            return;
        }
        let request = filters(ui, &mut self.photos.draft, self.photos.data.as_ref());
        let mut request = request;
        ui.add_space(12.0);
        let mut open = None;
        let photos = &mut self.photos;
        match &photos.data {
            Some(data) => {
                let pages = (data.total, data.page, data.items.len(), PAGE_SIZE);
                if let Some(page) = page_bar(ui, pages, true) {
                    request = Some(PhotoQuery {
                        page,
                        ..photos.query.clone()
                    });
                }
                ui.add_space(8.0);
                let by_month = matches!(photos.query.sort.as_str(), "" | "date_asc");
                open = gallery(
                    ui,
                    data,
                    &photos.thumbnails,
                    photos.incoming.is_some(),
                    by_month,
                    &mut photos.return_to,
                );
            }
            None if loading => loading_card(ui),
            None => message_card(
                ui,
                "Galeria indisponível",
                "Não foi possível ler as fotos e os vídeos do índice local.",
            ),
        }

        if let Some(query) = request {
            self.photos.query = query;
            self.photos.forget();
            self.load_photos();
            ui.ctx().request_repaint();
        }
        if let Some(id) = open {
            self.open_photo(id);
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn open_photo(&mut self, id: i64) {
        self.photos.close();
        self.photos.opened = Some(id);
        self.photos.focus_back = true;
        let file = self
            .photos
            .data
            .as_ref()
            .and_then(|data| data.items.iter().find(|item| item.id == id))
            .and_then(|item| item.file.clone());
        if let Some(file) = file {
            self.photos
                .large_read
                .start(move || Ok((id, read_preview(&file, DETAIL_SIDE))));
        }
    }

    fn photo_content(&mut self, ui: &mut egui::Ui) {
        let mut go = None;
        let mut reveal = None;
        let mut open = None;
        let photos = &mut self.photos;
        let items = photos.data.as_ref().map_or(&[][..], |data| &data.items);
        let position = items.iter().position(|item| Some(item.id) == photos.opened);
        let neighbour = |step: isize| {
            let index = position?.checked_add_signed(step)?;
            items.get(index).map(|item| item.id)
        };
        let (previous, next) = (neighbour(-1), neighbour(1));
        let mut back = false;
        ui.horizontal(|ui| {
            let button = ui.button("Voltar para a galeria");
            if std::mem::take(&mut photos.focus_back) {
                button.request_focus();
            }
            back = button.clicked();
            for (label, id) in [("Anterior", previous), ("Próxima", next)] {
                if ui
                    .add_enabled(id.is_some(), egui::Button::new(label))
                    .clicked()
                {
                    go = id;
                }
            }
        });
        ui.add_space(8.0);
        if photos.open_failed {
            announced(ui, "Não foi possível abrir o arquivo ou a pasta.");
        }
        if let Some(item) = position.and_then(|position| items.get(position)) {
            // The read under way may still be another item's.
            let reading = item.file.is_some() && photos.large_read.pending();
            (open, reveal) = item_detail(ui, item, &photos.large, reading);
        }

        if let Some(path) = open {
            photos.open_failed = (photos.open)(&path).is_err();
            ui.ctx().request_repaint();
        }
        if let Some(path) = reveal {
            self.photos.open_failed = (self.reveal)(&path).is_err();
            ui.ctx().request_repaint();
        }
        if back {
            self.photos.return_to = self.photos.opened;
            self.photos.close();
            ui.ctx().request_repaint();
        }
        if let Some(id) = go {
            self.open_photo(id);
            ui.ctx().request_repaint();
        }
    }
}

fn kind_name(value: &str) -> &str {
    match value {
        "photo" => "Fotos",
        "video" => "Vídeos",
        _ => value,
    }
}

fn sort_name(value: &str) -> &str {
    match value {
        "date_asc" => "Mais antigas",
        "name_asc" => "Nome A-Z",
        "name_desc" => "Nome Z-A",
        "size_desc" => "Maiores",
        "size_asc" => "Menores",
        _ => value,
    }
}

fn as_is(name: &str) -> &str {
    name
}

fn filters(
    ui: &mut egui::Ui,
    draft: &mut PhotoQuery,
    data: Option<&PhotoData>,
) -> Option<PhotoQuery> {
    let mut submitted = false;
    let kinds = ["photo".to_owned(), "video".to_owned()];
    let sorts = SORTS.map(str::to_owned);
    let cameras = data.map_or(&[][..], |data| &data.cameras);
    let locations = data.map_or(&[][..], |data| &data.locations);
    egui::Grid::new("photo-filters")
        .num_columns(4)
        .spacing([12.0, 8.0])
        .show(ui, |ui| {
            submitted |= field(ui, "Buscar", "Nome, data ou álbum", &mut draft.text);
            submitted |= field(ui, "Álbum/pasta", "", &mut draft.album);
            ui.end_row();
            submitted |= field(ui, "Data inicial", "AAAA-MM-DD", &mut draft.date_from);
            submitted |= field(ui, "Data final", "AAAA-MM-DD", &mut draft.date_to);
            ui.end_row();
            choice(
                ui,
                "Tipo",
                "Todos os tipos",
                &mut draft.media_type,
                &kinds,
                kind_name,
            );
            choice(
                ui,
                "Ordenação",
                "Mais recentes",
                &mut draft.sort,
                &sorts,
                sort_name,
            );
            ui.end_row();
            // Offered only when the index records them, or to take off one already chosen.
            let camera = !cameras.is_empty() || !draft.camera.is_empty();
            let location = !locations.is_empty() || !draft.location.is_empty();
            if camera {
                choice(ui, "Câmera", "Todas", &mut draft.camera, cameras, as_is);
            }
            if location {
                choice(
                    ui,
                    "Localização",
                    "Todas",
                    &mut draft.location,
                    locations,
                    as_is,
                );
            }
            if camera || location {
                ui.end_row();
            }
        });
    ui.add_space(8.0);

    let problem = draft.problem();
    let mut cleared = false;
    ui.horizontal_wrapped(|ui| {
        submitted |= ui
            .add_enabled(problem.is_none(), egui::Button::new("Filtrar"))
            .clicked();
        cleared = ui.button("Limpar").clicked();
        if let Some(problem) = problem {
            announced(ui, problem);
        }
    });

    if cleared {
        *draft = PhotoQuery::default();
        return Some(PhotoQuery::default());
    }
    (submitted && problem.is_none()).then(|| draft.clone())
}

// "2026-02-06 …" is grouped as "02/2026".
fn month(date: &str) -> String {
    match (date.get(..4), date.get(5..7)) {
        (Some(year), Some(month)) => format!("{month}/{year}"),
        _ => "Sem data".to_owned(),
    }
}

// Returns the item the user asked to open.
fn gallery(
    ui: &mut egui::Ui,
    data: &PhotoData,
    thumbnails: &HashMap<i64, Texture>,
    loading: bool,
    by_month: bool,
    return_to: &mut Option<i64>,
) -> Option<i64> {
    if data.items.is_empty() {
        ui.label("Nenhuma foto ou vídeo encontrado com esses filtros.");
        return None;
    }
    let mut open = None;
    egui::ScrollArea::vertical()
        .id_salt(("photos", data.page))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let gap = ui.spacing().item_spacing.x;
            let columns = ((ui.available_width() + gap) / (CARD_WIDTH + gap)).max(1.0) as usize;
            let same_group = |left: &PhotoItem, right: &PhotoItem| {
                !by_month || month(&left.date) == month(&right.date)
            };
            for group in data.items.chunk_by(same_group) {
                if by_month && let Some(first) = group.first() {
                    let title = month(&first.date);
                    let response = ui.heading(&title);
                    response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &title));
                }
                for row in group.chunks(columns) {
                    ui.horizontal_top(|ui| {
                        for item in row {
                            ui.push_id(item.id, |ui| {
                                let thumbnail = thumbnails.get(&item.id);
                                let waiting = loading && thumbnail.is_none() && item.file.is_some();
                                let button =
                                    card(ui, item, thumbnail.and_then(Option::as_ref), waiting);
                                if *return_to == Some(item.id) {
                                    *return_to = None;
                                    button.request_focus();
                                }
                                if button.gained_focus() {
                                    button.scroll_to_me(None);
                                }
                                if button.clicked() {
                                    open = Some(item.id);
                                }
                            });
                        }
                    });
                }
            }
        });
    open
}

fn picture(ui: &mut egui::Ui, texture: &egui::TextureHandle, name: &str, size: egui::Vec2) {
    ui.add(
        egui::Image::new(texture)
            .max_size(size)
            .alt_text(format!("Prévia de {name}")),
    );
}

fn card(
    ui: &mut egui::Ui,
    item: &PhotoItem,
    texture: Option<&egui::TextureHandle>,
    waiting: bool,
) -> egui::Response {
    let name = or_else(&item.name, "(sem nome)");
    let date = or_else(&item.date, "Data não identificada");
    let kind = if item.video { "Vídeo" } else { "Foto" };
    ui.allocate_ui_with_layout(
        egui::vec2(CARD_WIDTH, 0.0),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            egui::Frame::group(ui.style())
                .show(ui, |ui| {
                    ui.set_width(THUMBNAIL.x);
                    ui.allocate_ui_with_layout(
                        THUMBNAIL,
                        egui::Layout::centered_and_justified(egui::Direction::TopDown),
                        |ui| {
                            ui.set_min_size(THUMBNAIL);
                            match texture {
                                Some(texture) => picture(ui, texture, name, THUMBNAIL),
                                None if item.file.is_none() => {
                                    ui.label("Arquivo ausente");
                                }
                                None if waiting => {
                                    ui.label("Carregando prévia…");
                                }
                                None => {
                                    ui.label("Prévia indisponível");
                                }
                            }
                        },
                    );
                    ui.add(egui::Label::new(egui::RichText::new(name).strong()).truncate());
                    ui.add(egui::Label::new(format!("{kind} · {date}")).truncate());
                    let button = ui.button("Abrir");
                    let spoken = format!("Abrir: {name}, {kind}, {date}");
                    button.widget_info(|| WidgetInfo::labeled(Role::Button, true, &spoken));
                    button
                })
                .inner
        },
    )
    .inner
}

// Returns the file to open and the file to show in its folder.
fn item_detail(
    ui: &mut egui::Ui,
    item: &PhotoItem,
    large: &Texture,
    reading: bool,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let (mut open, mut reveal) = (None, None);
    egui::ScrollArea::vertical()
        .id_salt(("photo", item.id))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let name = or_else(&item.name, "(sem nome)");
            let title = ui.heading(name);
            title.widget_info(|| WidgetInfo::labeled(Role::Heading, true, name));
            match &item.file {
                Some(file) => {
                    ui.horizontal_wrapped(|ui| {
                        if is_media(file) && ui.button("Abrir no aplicativo padrão").clicked() {
                            open = Some(file.clone());
                        }
                        if reveal_button(ui, name) {
                            reveal = Some(file.clone());
                        }
                    });
                }
                None => {
                    ui.label("Arquivo ausente no disco.");
                }
            }
            if ui.button("Copiar caminho").clicked() {
                ui.ctx().copy_text(item.path.clone());
            }
            ui.add_space(8.0);
            match large {
                Some(texture) => {
                    let width = ui.available_width();
                    picture(ui, texture, name, egui::vec2(width, 360.0));
                }
                None if reading => loading_card(ui),
                None if item.video => {
                    ui.label("Para assistir, abra o vídeo no aplicativo padrão.");
                }
                None => {
                    ui.label("Prévia indisponível.");
                }
            }
            ui.add_space(8.0);
            heading(ui, "Informações");
            let dimensions = if item.width > 0 && item.height > 0 {
                format!("{} x {}", item.width, item.height)
            } else {
                "-".to_owned()
            };
            let megabytes = item.size_bytes as f64 / 1024.0 / 1024.0;
            for (label, value) in [
                ("Tipo", if item.video { "Vídeo" } else { "Foto" }),
                ("Data", or_else(&item.date, "-")),
                ("Tamanho", &format!("{megabytes:.2} MB")),
                ("Formato", or_else(&item.mime_type, "-")),
                ("Dimensões", &dimensions),
                ("Álbum", or_else(&item.album, "-")),
                ("Câmera", or_else(&item.camera, "-")),
                ("Localização", or_else(&item.location, "-")),
                ("Caminho", &item.path),
            ] {
                ui.label(format!("{label}: {value}"));
            }
        });
    (open, reveal)
}
