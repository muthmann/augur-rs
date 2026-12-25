//! Help inside the application, built from the user guides in `docs/`.
//!
//! The guides are compiled in, so the help works without a network and always
//! describes the running version. Three things read them: the help window, the
//! `?` buttons that show one section right where it is needed, and the "What to
//! do" links next to error messages.

mod markdown;

use std::sync::OnceLock;

use egui_phosphor::regular as phosphor;

use crate::{
    shortcuts::{self, Shortcut},
    theme::{self, palette_for_visuals, sp},
};
use markdown::{Block, Span};

const REPOSITORY: &str = "https://github.com/muthmann/augur-rs";

macro_rules! guides {
    ($($file:literal),* $(,)?) => {
        &[$(($file, include_str!(concat!("../../../docs/", $file)))),*]
    };
}

/// The guides in reading order. Links to any other document open on GitHub.
const GUIDES: &[(&str, &str)] = guides![
    "getting-started.md",
    "gui.md",
    "troubleshooting.md",
    "configuration.md",
    "recording.md",
    "cli.md",
    "releases.md",
];

/// Entry of the help window that is made from the shortcut list, not a guide.
const SHORTCUTS: &str = "shortcuts";

/// A section of a guide that a part of the user interface refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Topic {
    file: &'static str,
    slug: &'static str,
}

macro_rules! topics {
    ($($name:ident = $file:literal # $slug:literal;)*) => {
        impl Topic {
            $(pub(crate) const $name: Self = Self { file: $file, slug: $slug };)*
            #[cfg(test)]
            const ALL: &'static [Self] = &[$(Self::$name),*];
        }
    };
}

topics! {
    BIASES = "gui.md" # "biases";
    CAMERA_PARAMETERS = "gui.md" # "further-camera-settings";
    SENSOR_READOUT = "gui.md" # "sensor-readout";
    ROI = "gui.md" # "roi";
    PIXEL_MASK = "gui.md" # "pixel-mask";
    TRIGGERS = "gui.md" # "external-triggers";
    FILTERS = "gui.md" # "digital-filters";
    RECORDING = "gui.md" # "where-recordings-go";
    ACQUISITION_TIME = "gui.md" # "acquisition-time";
    PIXEL_SCALE = "gui.md" # "pixel-scale";
    PREVIEW_MODES = "gui.md" # "contrast-and-colors";
    LAYERS = "gui.md" # "layers";
    ANALYSIS = "gui.md" # "analysis-right-panel";
    PLUGINS = "gui.md" # "plugins";
    PLUGIN_MANAGER = "gui.md" # "plugin-manager";
    TIFF_EXPORT = "gui.md" # "tiff-export";
    STATISTICS = "gui.md" # "statistics";
}

struct Guide {
    file: &'static str,
    title: String,
    blocks: Vec<Block>,
}

struct Section<'a> {
    level: u8,
    slug: &'a str,
    title: String,
    /// The heading and everything below it, deeper sections included.
    blocks: &'a [Block],
}

impl Guide {
    fn sections(&self) -> impl Iterator<Item = Section<'_>> {
        self.blocks.iter().enumerate().filter_map(|(start, block)| {
            let Block::Heading { level, slug, text } = block else {
                return None;
            };
            let length = self.blocks[start + 1..]
                .iter()
                .position(
                    |block| matches!(block, Block::Heading { level: next, .. } if next <= level),
                )
                .map_or(self.blocks.len() - start, |length| length + 1);
            Some(Section {
                level: *level,
                slug,
                title: markdown::plain(text),
                blocks: &self.blocks[start..start + length],
            })
        })
    }

    fn section(&self, slug: &str) -> Option<Section<'_>> {
        self.sections().find(|section| section.slug == slug)
    }
}

fn guides() -> &'static [Guide] {
    static PARSED: OnceLock<Vec<Guide>> = OnceLock::new();
    PARSED.get_or_init(|| {
        GUIDES
            .iter()
            .map(|(file, source)| {
                let blocks = markdown::parse(source);
                let title = match blocks.first() {
                    Some(Block::Heading { text, .. }) => markdown::plain(text),
                    _ => (*file).to_owned(),
                };
                Guide {
                    file,
                    title,
                    blocks,
                }
            })
            .collect()
    })
}

fn guide(file: &str) -> Option<&'static Guide> {
    guides().iter().find(|guide| guide.file == file)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Place {
    file: String,
    slug: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Destination {
    Help(Place),
    Web(String),
}

/// Where a link in the guide `from` leads.
fn resolve(from: &str, link: &str) -> Option<Destination> {
    if link.starts_with("https://") {
        return Some(Destination::Web(link.to_owned()));
    }
    let (path, slug) = match link.split_once('#') {
        Some((path, slug)) => (path, Some(slug)),
        None => (link, None),
    };
    let mut parts = vec!["docs"];
    if path.is_empty() {
        parts.push(from);
    } else {
        for part in path.split('/') {
            match part {
                "." | "" => {}
                ".." => {
                    parts.pop()?;
                }
                part => parts.push(part),
            }
        }
    }
    if let ["docs", file] = parts.as_slice() {
        if guide(file).is_some() {
            return Some(Destination::Help(Place {
                file: (*file).to_owned(),
                slug: slug.map(str::to_owned),
            }));
        }
    }
    let anchor = slug.map(|slug| format!("#{slug}")).unwrap_or_default();
    Some(Destination::Web(format!(
        "{REPOSITORY}/blob/v{}/{}{anchor}",
        env!("CARGO_PKG_VERSION"),
        parts.join("/")
    )))
}

fn follow(ctx: &egui::Context, from: &str, link: &str) {
    match resolve(from, link) {
        Some(Destination::Web(url)) => ctx.open_url(egui::OpenUrl::new_tab(url)),
        Some(Destination::Help(place)) => request(ctx, place),
        None => {}
    }
}

fn request_id() -> egui::Id {
    egui::Id::new("help_window_request")
}

/// Asks the help window to show `place`. Callable from anywhere in the UI, the
/// separate preview window included; the main window draws the help.
fn request(ctx: &egui::Context, place: Place) {
    ctx.data_mut(|data| data.insert_temp(request_id(), place));
    ctx.request_repaint_of(egui::ViewportId::ROOT);
}

pub(crate) fn open_shortcuts(ctx: &egui::Context) {
    request(
        ctx,
        Place {
            file: SHORTCUTS.to_owned(),
            slug: None,
        },
    );
}

const POPUP_WIDTH: f32 = 380.0;
const POPUP_HEIGHT: f32 = 420.0;

/// `text` scrolls when it is long, `footer` stays visible below it.
fn popup<R>(
    button: &egui::Response,
    text: impl FnOnce(&mut egui::Ui) -> R,
    footer: impl FnOnce(&mut egui::Ui),
) {
    egui::Popup::from_toggle_button_response(button)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(POPUP_WIDTH)
        .show(|ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin::same(sp::SP_2 as i8))
                .show(ui, |ui| {
                    ui.set_width(POPUP_WIDTH);
                    egui::ScrollArea::vertical()
                        .max_height(POPUP_HEIGHT)
                        .show(ui, |ui| {
                            // Room for the scroll bar beside the text.
                            ui.set_width(POPUP_WIDTH - sp::SP_3);
                            text(ui)
                        });
                    footer(ui);
                });
        });
}

/// A `?` that shows the section of the guide about the control next to it.
pub(crate) fn button(ui: &mut egui::Ui, topic: Topic) {
    let response = theme::icon_button(ui, phosphor::QUESTION, "What is this?");
    popup(
        &response,
        |ui| {
            let Some(section) = guide(topic.file).and_then(|guide| guide.section(topic.slug))
            else {
                return;
            };
            if let Some(link) = markdown::show(ui, section.blocks, None).clicked {
                follow(ui.ctx(), topic.file, &link);
                ui.close();
            }
        },
        |ui| {
            ui.separator();
            if ui.link("Open in the help window").clicked() {
                request(
                    ui.ctx(),
                    Place {
                        file: topic.file.to_owned(),
                        slug: Some(topic.slug.to_owned()),
                    },
                );
                ui.close();
            }
        },
    );
}

/// [`button`] at the right end of the next line, without taking part in the
/// layout, for headers that offer no room of their own.
pub(crate) fn floating_button(ui: &mut egui::Ui, topic: Topic) {
    let line = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 18.0));
    let mut corner = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(line)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    button(&mut corner, topic);
}

/// A `?` inside a menu. A menu closes when a popup opens, so this one shows the
/// section in the help window.
pub(crate) fn menu_button(ui: &mut egui::Ui, topic: Topic) {
    if theme::icon_button(ui, phosphor::QUESTION, "What is this?").clicked() {
        request(
            ui.ctx(),
            Place {
                file: topic.file.to_owned(),
                slug: Some(topic.slug.to_owned()),
            },
        );
        ui.close();
    }
}

/// A `?` for text that a plugin supplies about itself.
pub(crate) fn plugin_button(ui: &mut egui::Ui, plugin_name: &str, source: &str) {
    let response = theme::icon_button(ui, phosphor::QUESTION, "About this plugin");
    popup(
        &response,
        |ui| {
            ui.label(egui::RichText::new(plugin_name).size(14.0).strong());
            let shown = markdown::show(ui, &markdown::parse(source), None);
            // Only web links: a plugin cannot know the guides of this version.
            if let Some(link) = shown.clicked.filter(|link| link.starts_with("https://")) {
                ui.ctx().open_url(egui::OpenUrl::new_tab(link));
            }
        },
        |_| {},
    );
}

/// The advice in the troubleshooting guide for `error`: the row whose problem
/// quotes a part of the message.
fn remedy(error: &str) -> Option<&'static [Span]> {
    let error = error.to_lowercase();
    guide("troubleshooting.md")?
        .blocks
        .iter()
        .filter_map(|block| match block {
            Block::Table { rows, .. } => Some(rows),
            _ => None,
        })
        .flatten()
        .find_map(|row| match row.as_slice() {
            [problem, advice] => problem
                .iter()
                .any(|span| {
                    span.code && span.text.len() > 8 && error.contains(&span.text.to_lowercase())
                })
                .then_some(advice.as_slice()),
            _ => None,
        })
}

/// A link below an error message to the advice for it, if there is any.
pub(crate) fn remedy_link(ui: &mut egui::Ui, error: &str) {
    let Some(advice) = remedy(error) else { return };
    let response = ui.link("What to do");
    popup(
        &response,
        |ui| {
            let shown = markdown::show(ui, &[Block::Paragraph(advice.to_vec())], None);
            if let Some(link) = shown.clicked {
                follow(ui.ctx(), "troubleshooting.md", &link);
                ui.close();
            }
        },
        |_| {},
    );
}

struct Hit {
    place: Place,
    title: String,
    guide: &'static str,
    excerpt: String,
}

const MAX_HITS: usize = 40;

/// Sections that contain every word of `query`, those with a match in the
/// heading first.
fn search(query: &str) -> Vec<Hit> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for guide in guides() {
        for section in guide.sections() {
            // Its own text only, or a match deep down would list every parent.
            let own = section.blocks[1..]
                .iter()
                .take_while(|block| !matches!(block, Block::Heading { .. }));
            let mut text = String::new();
            for block in own {
                block.plain_text(&mut text);
            }
            let title = section.title.to_lowercase();
            let body = text.to_lowercase();
            if !words
                .iter()
                .all(|word| title.contains(word) || body.contains(word))
            {
                continue;
            }
            let in_title = words.iter().filter(|word| title.contains(*word)).count();
            let line = text
                .lines()
                .find(|line| words.iter().any(|word| line.to_lowercase().contains(word)))
                .or_else(|| text.lines().next())
                .unwrap_or_default();
            hits.push((
                in_title,
                Hit {
                    place: Place {
                        file: guide.file.to_owned(),
                        slug: Some(section.slug.to_owned()),
                    },
                    title: section.title,
                    guide: &guide.title,
                    excerpt: excerpt(line, &words),
                },
            ));
        }
    }
    hits.sort_by_key(|(in_title, _)| std::cmp::Reverse(*in_title));
    hits.truncate(MAX_HITS);
    hits.into_iter().map(|(_, hit)| hit).collect()
}

/// About 140 characters of `line` around the first match.
fn excerpt(line: &str, words: &[String]) -> String {
    const LENGTH: usize = 140;
    let characters: Vec<char> = line.chars().collect();
    if characters.len() <= LENGTH {
        return line.to_owned();
    }
    let lower = line.to_lowercase();
    let first = words
        .iter()
        .filter_map(|word| lower.find(word.as_str()))
        .min()
        .map_or(0, |byte| lower[..byte].chars().count());
    let start = first.saturating_sub(40).min(characters.len() - LENGTH);
    let middle: String = characters[start..start + LENGTH].iter().collect();
    let before = if start > 0 { "\u{2026}" } else { "" };
    let after = if start + LENGTH < characters.len() {
        "\u{2026}"
    } else {
        ""
    };
    format!("{before}{}{after}", middle.trim())
}

pub(crate) struct HelpWindow {
    open: bool,
    place: Place,
    /// Heading to bring to the top with the next frame.
    scroll_to: Option<String>,
    history: Vec<Place>,
    query: String,
    focus_search: bool,
}

impl Default for HelpWindow {
    fn default() -> Self {
        Self {
            open: false,
            place: Place {
                file: "gui.md".to_owned(),
                slug: None,
            },
            scroll_to: None,
            history: Vec::new(),
            query: String::new(),
            focus_search: false,
        }
    }
}

const NAVIGATION_WIDTH: f32 = 190.0;

impl HelpWindow {
    pub(crate) fn open(&mut self) {
        self.open = true;
        self.focus_search = true;
    }

    fn go_to(&mut self, place: Place) {
        if place != self.place {
            self.history.push(std::mem::replace(&mut self.place, place));
        }
        self.scroll_to = Some(self.place.slug.clone().unwrap_or_default());
        self.query.clear();
    }

    pub(crate) fn show(&mut self, ctx: &egui::Context) {
        if Shortcut::Help.pressed(ctx) {
            if self.open {
                self.open = false;
            } else {
                self.open();
            }
        }
        if Shortcut::AllKeys.pressed(ctx) {
            open_shortcuts(ctx);
        }
        if let Some(place) = ctx.data_mut(|data| data.remove_temp::<Place>(request_id())) {
            self.open = true;
            self.go_to(place);
        }
        if !self.open {
            return;
        }
        let mut open = true;
        let screen = ctx.content_rect().size();
        theme::window(ctx, "Help")
            .open(&mut open)
            .default_size([780.0, 580.0])
            .min_size([480.0, 300.0])
            .max_size(screen - egui::vec2(40.0, 60.0))
            .show(ctx, |ui| self.contents(ui));
        self.open &= open && !theme::closed_by_escape(ctx, "Help");
    }

    fn contents(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!self.history.is_empty(), |ui| {
                if theme::icon_button(ui, phosphor::ARROW_LEFT, "Back").clicked() {
                    if let Some(place) = self.history.pop() {
                        self.scroll_to = Some(place.slug.clone().unwrap_or_default());
                        self.place = place;
                        self.query.clear();
                    }
                }
            });
            let search = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Search the help")
                    .desired_width(ui.available_width()),
            );
            if std::mem::take(&mut self.focus_search) {
                search.request_focus();
            }
        });
        ui.separator();

        let height = ui.available_height();
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(NAVIGATION_WIDTH, height),
                egui::Layout::top_down_justified(egui::Align::LEFT),
                |ui| {
                    ui.set_min_width(NAVIGATION_WIDTH);
                    egui::ScrollArea::vertical()
                        .id_salt("help_navigation")
                        .auto_shrink(false)
                        .show(ui, |ui| self.navigation(ui));
                },
            );
            ui.separator();
            ui.vertical(|ui| {
                ui.set_min_height(height);
                if self.query.trim().is_empty() {
                    self.page(ui);
                } else {
                    self.results(ui);
                }
            });
        });
    }

    fn navigation(&mut self, ui: &mut egui::Ui) {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        let mut target = None;
        let searching = !self.query.trim().is_empty();
        for guide in guides() {
            let current = !searching && self.place.file == guide.file;
            if ui.selectable_label(current, &guide.title).clicked() {
                target = Some((guide.file, None));
            }
            if !current {
                continue;
            }
            ui.indent(guide.file, |ui| {
                for section in guide.sections().filter(|section| section.level == 2) {
                    let selected = self.place.slug.as_deref() == Some(section.slug);
                    let label = egui::RichText::new(&section.title).size(11.5);
                    if ui.selectable_label(selected, label).clicked() {
                        target = Some((guide.file, Some(section.slug.to_owned())));
                    }
                }
            });
        }
        let current = !searching && self.place.file == SHORTCUTS;
        if ui.selectable_label(current, "Keyboard Shortcuts").clicked() {
            target = Some((SHORTCUTS, None));
        }
        if let Some((file, slug)) = target {
            self.go_to(Place {
                file: file.to_owned(),
                slug,
            });
        }
    }

    fn page(&mut self, ui: &mut egui::Ui) {
        let scroll_to = self.scroll_to.take();
        let mut area = egui::ScrollArea::vertical()
            // Every guide remembers its own position.
            .id_salt(("help_page", &self.place.file))
            .auto_shrink(false);
        if scroll_to.as_deref() == Some("") {
            area = area.vertical_scroll_offset(0.0);
        }
        let mut clicked = None;
        area.show(ui, |ui| {
            ui.set_max_width(ui.available_width().min(680.0) - sp::SP_3);
            match guide(&self.place.file) {
                Some(guide) => {
                    clicked = markdown::show(ui, &guide.blocks, scroll_to.as_deref()).clicked;
                }
                None => shortcut_sheet(ui),
            }
            ui.add_space(sp::SP_4);
        });
        if let Some(link) = clicked {
            match resolve(&self.place.file, &link) {
                Some(Destination::Help(place)) => self.go_to(place),
                Some(Destination::Web(url)) => ui.ctx().open_url(egui::OpenUrl::new_tab(url)),
                None => {}
            }
        }
    }

    fn results(&mut self, ui: &mut egui::Ui) {
        let hits = search(&self.query);
        let mut target = None;
        egui::ScrollArea::vertical()
            .id_salt("help_results")
            .auto_shrink(false)
            .show(ui, |ui| {
                if hits.is_empty() {
                    ui.label("Nothing found. Try a single word, such as \u{201C}trigger\u{201D}.");
                }
                let weak = palette_for_visuals(ui.visuals()).fg_3;
                for hit in hits {
                    if ui
                        .link(
                            egui::RichText::new(&hit.title)
                                .size(14.0)
                                .color(ui.visuals().hyperlink_color),
                        )
                        .clicked()
                    {
                        target = Some(hit.place);
                    }
                    ui.small(egui::RichText::new(hit.guide).color(weak));
                    ui.add(egui::Label::new(&hit.excerpt).wrap());
                    ui.add_space(sp::SP_3);
                }
            });
        if let Some(place) = target {
            self.go_to(place);
        }
    }
}

fn shortcut_sheet(ui: &mut egui::Ui) {
    let ink = palette_for_visuals(ui.visuals()).ink;
    ui.label(
        egui::RichText::new("Keyboard Shortcuts")
            .size(20.0)
            .strong()
            .color(ink),
    );
    ui.weak("Shortcuts pause while you type in a text field.");
    for (group, shortcuts) in shortcuts::GROUPS {
        ui.add_space(sp::SP_3);
        ui.label(egui::RichText::new(*group).size(13.5).strong().color(ink));
        egui::Grid::new(*group)
            .num_columns(2)
            .min_col_width(130.0)
            .spacing([sp::SP_4, sp::SP_1])
            .show(ui, |ui| {
                for shortcut in *shortcuts {
                    ui.label(
                        egui::RichText::new(shortcut.label(ui.ctx()))
                            .code()
                            .size(12.0),
                    );
                    ui.label(shortcut.description());
                    ui.end_row();
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::BTreeMap,
        path::{Component, Path, PathBuf},
    };

    #[test]
    fn every_topic_of_the_user_interface_is_in_the_guides() {
        for topic in Topic::ALL {
            let section = guide(topic.file).and_then(|guide| guide.section(topic.slug));
            assert!(
                section.is_some_and(|section| section.blocks.len() > 1),
                "{topic:?} has no text"
            );
        }
    }

    #[test]
    fn the_guide_lists_every_shortcut() {
        let guide = guide("gui.md").unwrap();
        let mut text = String::new();
        for block in guide.section("keyboard-shortcuts").unwrap().blocks {
            block.plain_text(&mut text);
        }
        for shortcut in shortcuts::GROUPS.iter().flat_map(|(_, list)| *list) {
            let row = format!("{} {}\n", shortcut.label_for(true), shortcut.description());
            assert!(text.contains(&row), "docs/gui.md lacks {row}");
        }
    }

    #[test]
    fn links_between_guides_stay_in_the_help() {
        assert_eq!(
            resolve("gui.md", "#roi"),
            Some(Destination::Help(Place {
                file: "gui.md".into(),
                slug: Some("roi".into())
            }))
        );
        assert_eq!(
            resolve("gui.md", "./configuration.md"),
            Some(Destination::Help(Place {
                file: "configuration.md".into(),
                slug: None
            }))
        );
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(
            resolve("gui.md", "../templates/plugin-repo/README.md#a"),
            Some(Destination::Web(format!(
                "{REPOSITORY}/blob/v{version}/templates/plugin-repo/README.md#a"
            )))
        );
    }

    #[test]
    fn search_finds_sections_by_all_words() {
        let hits = search("trigger channel");
        assert!(hits.iter().any(|hit| hit.place.file == "configuration.md"));
        assert_eq!(search("pixel scale")[0].title, "Pixel Scale");
        assert!(search("zzzz").is_empty());
        assert!(search("  ").is_empty());
    }

    #[test]
    fn an_excerpt_shows_the_match() {
        let line = format!("{} needle {}", "ä".repeat(200), "b".repeat(200));
        let shown = excerpt(&line, &["needle".into()]);
        assert!(shown.contains("needle"));
        assert!(shown.starts_with('\u{2026}') && shown.ends_with('\u{2026}'));
    }

    #[test]
    fn known_errors_come_with_advice() {
        assert!(remedy("failed: no Treuzell-compatible EVK device found (usb)").is_some());
        let no_camera = augur_core::CameraError::NoCamera {
            tried: String::new(),
        };
        assert!(remedy(&no_camera.to_string()).is_some());
        assert!(remedy("TOML parse error: missing field `biases`").is_some());
        assert!(remedy("something else").is_none());
    }

    fn markdown_files(folder: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                // Local notes that are not part of the repository.
                if !path.ends_with("docs/ai") {
                    markdown_files(&path, out);
                }
            } else if path.extension().is_some_and(|extension| extension == "md") {
                out.push(path);
            }
        }
    }

    fn normalized(path: &Path) -> PathBuf {
        let mut normal = PathBuf::new();
        for part in path.components() {
            match part {
                Component::CurDir => {}
                Component::ParentDir => {
                    normal.pop();
                }
                part => normal.push(part),
            }
        }
        normal
    }

    /// Runs with the normal test suite, so a renamed file or heading fails CI.
    #[test]
    fn every_link_in_the_documentation_leads_somewhere() {
        let root = normalized(&Path::new(env!("CARGO_MANIFEST_DIR")).join(".."));
        let mut files = vec![root.join("README.md")];
        markdown_files(&root.join("docs"), &mut files);
        markdown_files(&root.join("templates"), &mut files);

        let mut parsed = BTreeMap::new();
        for file in &files {
            parsed.insert(
                normalized(file),
                markdown::parse(&std::fs::read_to_string(file).unwrap()),
            );
        }
        let mut broken = Vec::new();
        for (file, blocks) in &parsed {
            let mut links = Vec::new();
            for block in blocks {
                block.links(&mut links);
            }
            for link in links {
                if link.contains("://") || link.starts_with("mailto:") {
                    continue;
                }
                let (path, slug) = link.split_once('#').unwrap_or((link, ""));
                let target = if path.is_empty() {
                    file.clone()
                } else {
                    normalized(&file.parent().unwrap().join(path))
                };
                let found = match parsed.get(&target) {
                    Some(_) if slug.is_empty() => true,
                    Some(blocks) => blocks.iter().any(
                        |block| matches!(block, Block::Heading { slug: known, .. } if known == slug),
                    ),
                    None => target.exists(),
                };
                if !found {
                    broken.push(format!("{}: {link}", file.display()));
                }
            }
        }
        assert!(broken.is_empty(), "broken links:\n{}", broken.join("\n"));
    }
}
