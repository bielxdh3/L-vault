//! The "Fotos e vídeos" screen: filters, a gallery of previews and one item with its metadata.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui::{self, WidgetInfo, accesskit::Role};

use super::{
    DesktopApp, Reader, Screen, announced, choice, field, heading, item_view, loading_card,
    message_card, or_else, page_bar, reveal_button,
};
use crate::photos::{
    PAGE_SIZE, PhotoData, PhotoItem, PhotoQuery, Preview, SORTS, is_media, read_photo, read_photos,
    read_preview,
};
use crate::timeline::TimelineDetail;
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
    // The user asked for another page or filter; the old data only holds the screen meanwhile.
    requested: bool,
    // The page asked for could not be read, so "Filtrar" takes the keyboard.
    refocus: bool,
    // The content search button gets the keyboard back after the search closes.
    search_focus: bool,
    // The filters in the form, and the ones last applied to the gallery.
    pub(super) draft: PhotoQuery,
    pub(super) query: PhotoQuery,
    // The item asked for; the gallery is shown while there is none.
    pub(super) opened: Option<i64>,
    // The item shown on the detail screen, which may not be on the gallery page.
    pub(super) detail: Option<PhotoItem>,
    pub(super) detail_read: Reader<PhotoItem>,
    // Where "back" returns when the detail was opened from the timeline.
    pub(super) timeline_origin: Option<TimelineDetail>,
    pub(super) large: Texture,
    // The preview comes with the item it was read for, which may no longer be the one open.
    pub(super) large_read: Reader<(i64, Option<Preview>)>,
    pub(super) thumbnails: HashMap<i64, Texture>,
    // Previews of the page shown, one at a time; dropping it stops the thread behind it.
    pub(super) incoming: Option<Receiver<(i64, Option<Preview>)>>,
    // Hands an allowed media file or temporary generic copy to its default app. Tests replace it.
    pub(super) open: fn(&Path) -> std::io::Result<()>,
    pub(super) open_failed: bool,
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
            requested: false,
            refocus: false,
            search_focus: false,
            draft: PhotoQuery::default(),
            query: PhotoQuery::default(),
            opened: None,
            detail: None,
            detail_read: Reader::new("lvault-photo-detail"),
            timeline_origin: None,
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
        self.detail = None;
        self.timeline_origin = None;
        self.large = None;
        self.open_failed = false;
        // The read under way keeps its place, so the next one waits; its result is dropped.
        self.large_read.queued = None;
        self.detail_read.queued = None;
    }

    // Drops what was read; the filters stay.
    pub(super) fn forget(&mut self) {
        self.close();
        self.data = None;
        self.failed = false;
        self.requested = false;
        self.refocus = false;
        self.search_focus = false;
        self.stamp = Stamp::default();
        self.thumbnails.clear();
        self.incoming = None;
        self.return_to = None;
    }

    // Drops the list read while keeping a different item open across a vault refresh.
    pub(super) fn refresh(&mut self) {
        self.read = Reader::new(self.read.name);
        self.data = None;
        self.failed = false;
        self.requested = false;
        self.refocus = false;
        self.search_focus = false;
        self.stamp = Stamp::default();
        self.thumbnails.clear();
        self.incoming = None;
    }

    // Stops waiting for reads of a vault being left.
    pub(super) fn leave(&mut self) {
        self.read = Reader::new(self.read.name);
        self.large_read = Reader::new(self.large_read.name);
        self.detail_read = Reader::new(self.detail_read.name);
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
        let opened = self.opened;
        let current = opened.and_then(|id| data.items.iter().find(|item| item.id == id).cloned());
        if opened.is_some() && current.is_none() && self.timeline_origin.is_none() {
            self.return_to = opened;
            self.close();
        } else if let Some(item) = current
            && self.detail.as_ref() != Some(&item)
        {
            self.show_detail(item);
        }
        self.data = Some(data);
    }

    fn show_detail(&mut self, item: PhotoItem) {
        let id = item.id;
        let file = item.file.clone();
        self.detail = Some(item);
        if let Some(file) = file {
            self.large_read
                .start(move || Ok((id, read_preview(&file, DETAIL_SIDE))));
        }
    }

    pub(super) fn poll(&mut self, context: &egui::Context) {
        if let Some(result) = self.read.poll(context) {
            self.failed = result.is_err();
            self.stamp.finish(result.is_ok());
            // A failed refresh, as while a backup writes, keeps the gallery, but the old one
            // never stands for another request.
            let requested = std::mem::take(&mut self.requested);
            match result {
                Ok(data) => self.publish(data),
                Err(_) if requested => {
                    self.data = None;
                    self.thumbnails.clear();
                    self.incoming = None;
                    self.refocus = true;
                }
                Err(_) => {}
            }
        }
        if let Some(result) = self.large_read.poll(context)
            && let Ok((id, preview)) = result
            && self.opened == Some(id)
        {
            self.large = texture(context, format!("photo-large-{id}"), preview);
        }
        if let Some(result) = self.detail_read.poll(context)
            && self.timeline_origin.is_some()
            && self.detail.is_none()
            && let Ok(item) = result
            && self.opened == Some(item.id)
        {
            self.show_detail(item);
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

// The path is one argument of the system's file manager; no shell command receives the contents.
#[cfg(windows)]
fn open_with_default(path: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt as _;

    let path = file_manager_path(path)?;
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

#[cfg(windows)]
fn file_manager_path(path: &Path) -> std::io::Result<PathBuf> {
    crate::dashboard::lexical_path(path).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the file manager path must be absolute",
        )
    })
}

#[cfg(not(windows))]
fn open_with_default(_: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn file_manager_path_removes_the_windows_verbatim_prefix() {
        let path = file_manager_path(Path::new(r"\\?\C:\vault\notes.txt"))
            .expect("normalize a canonical Windows path for Explorer");

        assert_eq!(path, PathBuf::from(r"C:\vault\notes.txt"));
        assert!(!path.to_string_lossy().starts_with(r"\\?\"));
    }
}

impl DesktopApp {
    pub(super) fn photos_loading(&self) -> bool {
        let photos = &self.photos;
        (photos.requested || photos.data.is_none() && !photos.failed) && photos.read.pending()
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
        self.header(ui, "Fotos e vídeos");
        if self.search.open {
            let program = self.program;
            self.search
                .show(ui, self.dashboard_root.as_deref(), program);
            if !self.search.open {
                self.photos.search_focus = true;
            }
            return;
        }
        if self.photos.opened.is_some() {
            self.photo_content(ui);
            return;
        }
        self.removal_card(ui, None);
        let loading = self.photos_loading();
        if self.photos.data.is_none() && self.dashboard_root.is_none() {
            message_card(
                ui,
                "Nenhum cofre aberto",
                "Abra um cofre para ver as fotos e os vídeos.",
            );
            return;
        }
        let mut search = false;
        if self.dashboard_root.is_some() {
            ui.horizontal(|ui| {
                let button = ui.button("Buscar no conteúdo");
                if std::mem::take(&mut self.photos.search_focus) {
                    button.request_focus();
                }
                search = button.clicked();
            });
            ui.add_space(8.0);
        }
        if search {
            self.search.begin();
            return;
        }
        // A card no longer listed, or a page that failed, hands the focus to the filter button.
        let photos = &mut self.photos;
        let gone = !loading
            && photos.return_to.is_some_and(|id| {
                let listed = |data: &PhotoData| data.items.iter().any(|item| item.id == id);
                !photos.data.as_ref().is_some_and(listed)
            });
        if gone {
            photos.return_to = None;
        }
        // Someone already typing the next search keeps the field.
        let refocus = std::mem::take(&mut photos.refocus) && !ui.ctx().text_edit_focused();
        let mut request = filters(ui, &mut photos.draft, photos.data.as_ref(), gone || refocus);
        ui.add_space(12.0);
        let mut open = None;
        match &photos.data {
            Some(data) => {
                let pages = (data.total, data.page, data.items.len(), PAGE_SIZE);
                // The same pager widgets stay through a read, so the focused one keeps its identity.
                if let Some(page) = page_bar(ui, pages, !loading) {
                    request = Some(PhotoQuery {
                        page,
                        ..photos.query.clone()
                    });
                }
                ui.add_space(8.0);
                let by_month = matches!(photos.query.sort.as_str(), "" | "date_asc");
                if loading {
                    loading_card(ui);
                } else {
                    open = gallery(
                        ui,
                        data,
                        &photos.thumbnails,
                        photos.incoming.is_some(),
                        by_month,
                        &mut photos.return_to,
                    );
                }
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
            self.photos.failed = false;
            self.photos.return_to = None;
            self.load_photos();
            self.photos.requested = self.photos.read.pending();
            if !self.photos.requested {
                self.photos.forget();
            }
            ui.ctx().request_repaint();
        }
        if let Some(id) = open {
            self.open_photo(id);
            self.photos.focus_back = true;
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn open_photo(&mut self, id: i64) {
        self.photos.close();
        self.actions.removal.dismiss();
        self.photos.opened = Some(id);
        if let Some(item) = self
            .photos
            .data
            .as_ref()
            .and_then(|data| data.items.iter().find(|item| item.id == id))
            .cloned()
        {
            self.photos.show_detail(item);
        }
    }

    pub(super) fn open_photo_from_timeline(&mut self, id: i64, detail: TimelineDetail) {
        if self.dashboard_root.is_none() {
            return;
        }
        self.photos.close();
        self.actions.removal.dismiss();
        self.navigate_to(Screen::Photos);
        self.photos.opened = Some(id);
        self.photos.timeline_origin = Some(detail);
        self.photos.focus_back = true;
        if let Some(item) = self
            .photos
            .data
            .as_ref()
            .and_then(|data| data.items.iter().find(|item| item.id == id))
            .cloned()
        {
            self.photos.show_detail(item);
        } else if let Some(root) = self.dashboard_root.clone() {
            self.photos.detail_read.start(move || read_photo(&root, id));
        }
    }

    fn photo_content(&mut self, ui: &mut egui::Ui) {
        let mut go = None;
        let mut reveal = None;
        let mut open = None;
        let mut remove = None;
        let stored = self.photos.detail.as_ref().map(|item| item.path.clone());
        let removable = self.actions.removal.idle() && !self.busy;
        let photos = &mut self.photos;
        let from_timeline = photos.timeline_origin.is_some();
        let items = photos.data.as_ref().map_or(&[][..], |data| &data.items);
        let position = photos
            .detail
            .as_ref()
            .filter(|item| Some(item.id) == photos.opened)
            .and_then(|item| items.iter().position(|listed| listed.id == item.id));
        let neighbour = |step: isize| {
            let index = position?.checked_add_signed(step)?;
            items.get(index).map(|item| item.id)
        };
        let (previous, next) = if from_timeline {
            (None, None)
        } else {
            (neighbour(-1), neighbour(1))
        };
        let mut back = false;
        ui.horizontal(|ui| {
            let label = if from_timeline {
                "Voltar para a linha do tempo"
            } else {
                "Voltar para a galeria"
            };
            let button = ui.button(label);
            if std::mem::take(&mut photos.focus_back) {
                button.request_focus();
            }
            back = button.clicked();
            if !from_timeline {
                for (label, id) in [("Anterior", previous), ("Próxima", next)] {
                    let step = ui.add_enabled(id.is_some(), egui::Button::new(label));
                    // At an end of the list the button under the keyboard stops working.
                    if id.is_none() && step.lost_focus() {
                        button.request_focus();
                    }
                    if step.clicked() {
                        go = id;
                    }
                }
            }
        });
        ui.add_space(8.0);
        if photos.open_failed {
            announced(ui, "Não foi possível abrir o arquivo ou a pasta.");
        }
        // Drawn through `self` below, so the borrow of the gallery is taken again afterwards.
        self.removal_card(ui, stored.as_deref());
        let photos = &mut self.photos;
        if let Some(item) = photos
            .detail
            .as_ref()
            .filter(|item| Some(item.id) == photos.opened)
        {
            // The read under way may still be another item's.
            let reading = item.file.is_some() && photos.large_read.pending();
            // A fixed id: the failure message above must not rename the buttons below it.
            let fixed = egui::UiBuilder::new().scope_id(egui::Id::unique("photo-detail"));
            (open, reveal, remove) = ui
                .scope_builder(fixed, |ui| {
                    item_detail(ui, item, &photos.large, reading, removable)
                })
                .inner;
        } else if photos.opened.is_some() && photos.detail_read.pending() {
            loading_card(ui);
        } else if photos.opened.is_some() {
            message_card(
                ui,
                "Foto ou vídeo indisponível",
                "Não foi possível ler este item no índice local.",
            );
        }

        if let Some(path) = open {
            photos.open_failed = (photos.open)(&path).is_err();
            ui.ctx().request_repaint();
        }
        if let Some(path) = reveal {
            self.photos.open_failed = (self.reveal)(&path).is_err();
            ui.ctx().request_repaint();
        }
        if let Some(stored) = remove {
            self.ask_removal(ui.ctx(), stored);
        }
        if back {
            self.actions.removal.dismiss();
            if let Some(detail) = self.photos.timeline_origin {
                self.photos.close();
                self.return_to_timeline(detail);
            } else {
                self.photos.return_to = self.photos.opened;
                self.photos.close();
            }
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
    focus: bool,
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
        let filter = ui.add_enabled(problem.is_none(), egui::Button::new("Filtrar"));
        let clear = ui.button("Limpar");
        if focus {
            // A draft with a problem disables "Filtrar".
            let target = if problem.is_none() { &filter } else { &clear };
            target.request_focus();
        }
        submitted |= filter.clicked();
        cleared = clear.clicked();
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

// Returns the file to open, the file to show in its folder and the stored path to delete.
fn item_detail(
    ui: &mut egui::Ui,
    item: &PhotoItem,
    large: &Texture,
    reading: bool,
    removable: bool,
) -> (Option<PathBuf>, Option<PathBuf>, Option<String>) {
    let (mut open, mut reveal, mut remove) = (None, None, None);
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
            ui.horizontal_wrapped(|ui| {
                if ui.button("Copiar caminho").clicked() {
                    ui.ctx().copy_text(item.path.clone());
                }
                if !item.path.is_empty() && item_view::delete_button(ui, name, removable) {
                    remove = Some(item.path.clone());
                }
            });
            ui.add_space(8.0);
            match large {
                Some(texture) => {
                    let width = ui.available_width();
                    picture(ui, texture, name, egui::vec2(width, 360.0));
                }
                None if reading => loading_card(ui),
                None if item.video => {}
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
    (open, reveal, remove)
}
