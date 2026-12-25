//! Markdown as the help shows it: headings, paragraphs, lists, tables, code,
//! and links. Everything else in a source is shown as plain text.

use egui_phosphor::regular as phosphor;
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::theme::{palette_for_visuals, radius, sp};

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Span {
    pub(crate) text: String,
    pub(crate) strong: bool,
    pub(crate) emphasis: bool,
    pub(crate) code: bool,
    pub(crate) link: Option<String>,
}

pub(crate) type Text = Vec<Span>;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Block {
    Heading {
        level: u8,
        /// Anchor, built like GitHub builds it, so links work in both places.
        slug: String,
        text: Text,
    },
    Paragraph(Text),
    Code(String),
    List {
        /// Number of the first item, or `None` for bullets.
        start: Option<u64>,
        items: Vec<Vec<Block>>,
    },
    Table {
        header: Vec<Text>,
        rows: Vec<Vec<Text>>,
    },
    Quote(Vec<Block>),
}

pub(crate) fn plain(text: &[Span]) -> String {
    text.iter().map(|span| span.text.as_str()).collect()
}

impl Block {
    pub(crate) fn plain_text(&self, out: &mut String) {
        let mut line = |text: &str| {
            out.push_str(text);
            out.push('\n');
        };
        match self {
            Self::Heading { text, .. } | Self::Paragraph(text) => line(&plain(text)),
            Self::Code(code) => line(code),
            Self::List { items, .. } => {
                for block in items.iter().flatten() {
                    block.plain_text(out);
                }
            }
            Self::Table { header, rows } => {
                for row in std::iter::once(header).chain(rows) {
                    line(
                        &row.iter()
                            .map(|cell| plain(cell))
                            .collect::<Vec<_>>()
                            .join(" "),
                    );
                }
            }
            Self::Quote(blocks) => {
                for block in blocks {
                    block.plain_text(out);
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn links<'a>(&'a self, out: &mut Vec<&'a str>) {
        let mut spans = |text: &'a [Span]| {
            out.extend(text.iter().filter_map(|span| span.link.as_deref()));
        };
        match self {
            Self::Heading { text, .. } | Self::Paragraph(text) => spans(text),
            Self::Code(_) => {}
            Self::Table { header, rows } => {
                for cell in header.iter().chain(rows.iter().flatten()) {
                    spans(cell);
                }
            }
            Self::List { items, .. } => {
                for block in items.iter().flatten() {
                    block.links(out);
                }
            }
            Self::Quote(blocks) => {
                for block in blocks {
                    block.links(out);
                }
            }
        }
    }
}

/// The anchor GitHub gives a heading.
fn slug(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            '-' | '_' => Some(c),
            c if c.is_alphanumeric() => Some(c.to_ascii_lowercase()),
            _ => None,
        })
        .collect()
}

pub(crate) fn parse(source: &str) -> Vec<Block> {
    let events: Vec<_> = Parser::new_ext(source, Options::ENABLE_TABLES).collect();
    let mut reader = Reader {
        events: events.into_iter().peekable(),
        slugs: Vec::new(),
    };
    reader.blocks()
}

struct Reader<'a> {
    events: std::iter::Peekable<std::vec::IntoIter<Event<'a>>>,
    slugs: Vec<String>,
}

impl Reader<'_> {
    /// Blocks up to the end of the surrounding container.
    fn blocks(&mut self) -> Vec<Block> {
        let mut blocks = Vec::new();
        while let Some(event) = self.events.peek() {
            match event {
                Event::End(_) => {
                    self.events.next();
                    break;
                }
                Event::Start(tag) if !is_inline(tag) => {
                    let tag = tag.clone();
                    self.events.next();
                    self.block(tag, &mut blocks);
                }
                Event::Rule | Event::Html(_) => {
                    self.events.next();
                }
                _ => {
                    let text = self.text(false);
                    blocks.push(Block::Paragraph(text));
                }
            }
        }
        blocks
    }

    fn block(&mut self, tag: Tag<'_>, blocks: &mut Vec<Block>) {
        match tag {
            Tag::Heading { level, .. } => {
                let text = self.text(true);
                let base = slug(&plain(&text));
                let repeats = self.slugs.iter().filter(|known| **known == base).count();
                self.slugs.push(base.clone());
                blocks.push(Block::Heading {
                    level: match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        _ => 3,
                    },
                    slug: if repeats == 0 {
                        base
                    } else {
                        format!("{base}-{repeats}")
                    },
                    text,
                });
            }
            Tag::CodeBlock(CodeBlockKind::Fenced(_) | CodeBlockKind::Indented) => {
                let code = plain(&self.text(true));
                blocks.push(Block::Code(code.trim_end().to_owned()));
            }
            Tag::List(start) => {
                let mut items = Vec::new();
                while let Some(Event::Start(Tag::Item)) = self.events.next() {
                    items.push(self.blocks());
                }
                blocks.push(Block::List { start, items });
            }
            Tag::BlockQuote(_) => {
                let inner = self.blocks();
                blocks.push(Block::Quote(inner));
            }
            Tag::Table(_) => blocks.push(self.table()),
            Tag::HtmlBlock => {
                self.blocks();
            }
            _ => {
                let text = self.text(true);
                if !text.is_empty() {
                    blocks.push(Block::Paragraph(text));
                }
            }
        }
    }

    fn table(&mut self) -> Block {
        let mut header = Vec::new();
        let mut rows = Vec::new();
        while let Some(event) = self.events.next() {
            match event {
                Event::Start(Tag::TableHead) => header = self.cells(),
                Event::Start(Tag::TableRow) => rows.push(self.cells()),
                _ => break,
            }
        }
        Block::Table { header, rows }
    }

    fn cells(&mut self) -> Vec<Text> {
        let mut cells = Vec::new();
        while let Some(Event::Start(Tag::TableCell)) = self.events.next() {
            cells.push(self.text(true));
        }
        cells
    }

    /// Inline text. With `closed`, up to and including the end of its
    /// container; without, up to the next thing that is not inline.
    fn text(&mut self, closed: bool) -> Text {
        let mut text = Text::new();
        let mut style = Span::default();
        let mut depth = 0;
        while let Some(event) = self.events.peek() {
            let piece = match event {
                Event::Text(piece) => Some((piece.to_string(), false)),
                Event::InlineHtml(piece) | Event::Html(piece) => Some((piece.to_string(), false)),
                Event::Code(piece) => Some((piece.to_string(), true)),
                Event::SoftBreak => Some((" ".to_owned(), false)),
                Event::HardBreak => Some(("\n".to_owned(), false)),
                Event::Start(tag) if is_inline(tag) => {
                    depth += 1;
                    match tag {
                        Tag::Strong => style.strong = true,
                        Tag::Emphasis => style.emphasis = true,
                        Tag::Link { dest_url, .. } => style.link = Some(dest_url.to_string()),
                        _ => {}
                    }
                    None
                }
                Event::End(end) if depth > 0 => {
                    depth -= 1;
                    match end {
                        TagEnd::Strong => style.strong = false,
                        TagEnd::Emphasis => style.emphasis = false,
                        TagEnd::Link => style.link = None,
                        _ => {}
                    }
                    None
                }
                Event::End(_) => {
                    if closed {
                        self.events.next();
                    }
                    break;
                }
                _ if closed => None,
                _ => break,
            };
            self.events.next();
            let Some((piece, code)) = piece else { continue };
            let span = Span {
                text: piece,
                code,
                ..style.clone()
            };
            match text.last_mut() {
                Some(last)
                    if (last.strong, last.emphasis, last.code, &last.link)
                        == (span.strong, span.emphasis, span.code, &span.link) =>
                {
                    last.text.push_str(&span.text);
                }
                _ => text.push(span),
            }
        }
        text
    }
}

fn is_inline(tag: &Tag<'_>) -> bool {
    matches!(
        tag,
        Tag::Strong | Tag::Emphasis | Tag::Strikethrough | Tag::Link { .. } | Tag::Image { .. }
    )
}

/// What the reader did while the blocks were shown.
#[derive(Default)]
pub(crate) struct Shown {
    pub(crate) clicked: Option<String>,
}

/// `scroll_to` is the slug of the heading to bring to the top.
pub(crate) fn show(ui: &mut egui::Ui, blocks: &[Block], scroll_to: Option<&str>) -> Shown {
    let mut shown = Shown::default();
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(0.0, sp::SP_2);
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
        show_blocks(ui, blocks, scroll_to, &mut shown);
    });
    shown
}

fn show_blocks(ui: &mut egui::Ui, blocks: &[Block], scroll_to: Option<&str>, shown: &mut Shown) {
    for (index, block) in blocks.iter().enumerate() {
        ui.push_id(index, |ui| match block {
            Block::Heading { level, slug, text } => {
                if index > 0 {
                    ui.add_space(if *level <= 2 { sp::SP_3 } else { sp::SP_1 });
                }
                let ink = palette_for_visuals(ui.visuals()).ink;
                let size = match level {
                    1 => 20.0,
                    2 => 16.0,
                    _ => 13.5,
                };
                let heading = ui.label(
                    egui::RichText::new(plain(text))
                        .size(size)
                        .strong()
                        .color(ink),
                );
                if scroll_to == Some(slug.as_str()) {
                    heading.scroll_to_me(Some(egui::Align::TOP));
                }
            }
            Block::Paragraph(text) => show_text(ui, text, false, shown),
            Block::Code(code) => show_code(ui, code),
            Block::List { start, items } => {
                for (number, item) in items.iter().enumerate() {
                    ui.push_id(number, |ui| {
                        ui.horizontal_top(|ui| {
                            let marker = match start {
                                Some(start) => format!("{}.", start + number as u64),
                                None => "\u{2022}".to_owned(),
                            };
                            ui.allocate_ui_with_layout(
                                egui::vec2(18.0, 0.0),
                                egui::Layout::left_to_right(egui::Align::TOP),
                                |ui| {
                                    ui.set_min_width(18.0);
                                    ui.weak(marker);
                                },
                            );
                            ui.vertical(|ui| show_blocks(ui, item, scroll_to, shown));
                        });
                    });
                }
            }
            Block::Table { header, rows } => show_table(ui, header, rows, shown),
            Block::Quote(blocks) => {
                ui.indent("quote", |ui| show_blocks(ui, blocks, scroll_to, shown));
            }
        });
    }
}

fn show_text(ui: &mut egui::Ui, text: &[Span], strong: bool, shown: &mut Shown) {
    let is_mac = ui.ctx().os().is_mac();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(0.0, 2.0);
        for span in text {
            // The guides name the keys of a Mac. On its own, the symbol is the
            // subject of a sentence about exactly that.
            let content = if span.code && !is_mac && span.text != "\u{2318}" {
                span.text.replace('\u{2318}', "Ctrl+")
            } else {
                span.text.clone()
            };
            let mut rich = egui::RichText::new(content);
            if strong || span.strong {
                rich = rich.strong();
            }
            if span.emphasis {
                rich = rich.italics();
            }
            if span.code {
                rich = rich.code().size(11.5);
            }
            match &span.link {
                Some(target) => {
                    let link = ui.link(rich);
                    let link = if target.starts_with("https://") {
                        link.on_hover_text(target)
                    } else {
                        link
                    };
                    if link.clicked() {
                        shown.clicked = Some(target.clone());
                    }
                }
                None => {
                    ui.label(rich);
                }
            }
        }
    });
}

fn show_code(ui: &mut egui::Ui, code: &str) {
    let palette = palette_for_visuals(ui.visuals());
    egui::Frame::NONE
        .fill(palette.bg_2)
        .corner_radius(radius::R_2)
        .inner_margin(egui::Margin::same(sp::SP_2 as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                if crate::theme::icon_button(ui, phosphor::COPY, "Copy").clicked() {
                    ui.ctx().copy_text(code.to_owned());
                }
                ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                    ui.label(
                        egui::RichText::new(code)
                            .monospace()
                            .size(11.5)
                            .color(palette.fg_1),
                    );
                });
            });
        });
}

const CELL_PADDING: f32 = 12.0;

/// Column widths for `available` points. Narrow columns keep their natural
/// width, the others share what is left in proportion to what they need.
fn column_widths(natural: &[f32], available: f32) -> Vec<f32> {
    if natural.iter().sum::<f32>() <= available {
        return natural.to_vec();
    }
    let mut widths = natural.to_vec();
    let mut open: Vec<usize> = (0..natural.len()).collect();
    let mut left = available;
    loop {
        let share = left / open.len().max(1) as f32;
        let (narrow, wide): (Vec<_>, Vec<_>) =
            open.iter().partition(|column| natural[**column] <= share);
        if narrow.is_empty() || wide.is_empty() {
            break;
        }
        left -= narrow.iter().map(|column| natural[*column]).sum::<f32>();
        open = wide;
    }
    let needed: f32 = open.iter().map(|column| natural[*column]).sum();
    for column in open {
        widths[column] = left * natural[column] / needed;
    }
    widths
}

fn show_table(ui: &mut egui::Ui, header: &[Text], rows: &[Vec<Text>], shown: &mut Shown) {
    let palette = palette_for_visuals(ui.visuals());
    let font = egui::TextStyle::Body.resolve(ui.style());
    let natural: Vec<f32> = (0..header.len())
        .map(|column| {
            std::iter::once(header)
                .chain(rows.iter().map(Vec::as_slice))
                .filter_map(|row| row.get(column))
                .map(|cell| {
                    let text = plain(cell);
                    let galley = ui
                        .ctx()
                        .fonts_mut(|fonts| fonts.layout_no_wrap(text, font.clone(), palette.fg_1));
                    // Monospaced and strong parts are wider than the body font.
                    galley.size().x * 1.12 + CELL_PADDING
                })
                .fold(0.0, f32::max)
        })
        .collect();
    let widths = column_widths(&natural, ui.available_width());
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = sp::SP_1;
        for (index, row) in std::iter::once(header)
            .chain(rows.iter().map(Vec::as_slice))
            .enumerate()
        {
            ui.push_id(index, |ui| {
                let response = ui.horizontal_top(|ui| {
                    for (column, cell) in row.iter().enumerate() {
                        ui.push_id(column, |ui| {
                            ui.allocate_ui_with_layout(
                                egui::vec2(widths[column], 0.0),
                                egui::Layout::top_down(egui::Align::LEFT),
                                |ui| {
                                    ui.set_min_width(widths[column]);
                                    ui.set_max_width(widths[column] - CELL_PADDING);
                                    show_text(ui, cell, index == 0, shown);
                                },
                            );
                        });
                    }
                });
                let rect = response.response.rect;
                ui.painter().hline(
                    rect.x_range(),
                    rect.bottom() + 1.0,
                    egui::Stroke::new(1.0, palette.line),
                );
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_markdown_the_guides_use() {
        let blocks = parse(
            "# Title\n\nSome **bold** `code` and a [link](./a.md#b).\nNext line.\n\n\
             - one\n- two\n\n  more\n\n3. three\n\n| A | B |\n|---|---|\n| `x` | y |\n\n\
             ```bash\nrun\n```\n\n## Title\n",
        );
        assert!(matches!(&blocks[0], Block::Heading { level: 1, slug, .. } if slug == "title"));
        let Block::Paragraph(text) = &blocks[1] else {
            panic!("{blocks:?}")
        };
        assert_eq!(plain(text), "Some bold code and a link. Next line.");
        assert!(text[1].strong && text[3].code);
        assert_eq!(text[5].link.as_deref(), Some("./a.md#b"));
        let Block::List { start: None, items } = &blocks[2] else {
            panic!("{blocks:?}")
        };
        assert_eq!((items.len(), items[1].len()), (2, 2));
        assert!(matches!(&blocks[3], Block::List { start: Some(3), .. }));
        let Block::Table { header, rows } = &blocks[4] else {
            panic!("{blocks:?}")
        };
        assert_eq!(plain(&header[1]), "B");
        assert!(rows[0][0][0].code);
        assert_eq!(blocks[5], Block::Code("run".into()));
        assert!(matches!(&blocks[6], Block::Heading { slug, .. } if slug == "title-1"));
        assert_eq!(blocks.len(), 7);
    }

    #[test]
    fn anchors_match_the_ones_on_github() {
        assert_eq!(
            slug("Camera Settings (left panel)"),
            "camera-settings-left-panel"
        );
        assert_eq!(slug("Status And Diagnostics"), "status-and-diagnostics");
        assert_eq!(slug("pixel_mask"), "pixel_mask");
        assert_eq!(slug("2D & 3D"), "2d--3d");
    }

    #[test]
    fn wide_columns_give_way_to_narrow_ones() {
        assert_eq!(column_widths(&[50.0, 60.0], 200.0), [50.0, 60.0]);
        assert_eq!(column_widths(&[50.0, 400.0], 200.0), [50.0, 150.0]);
        let widths = column_widths(&[50.0, 300.0, 600.0], 350.0);
        assert_eq!(widths, [50.0, 100.0, 200.0]);
    }
}
