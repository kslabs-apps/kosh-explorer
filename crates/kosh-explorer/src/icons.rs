//! Zero-dependency monochrome vector icon family for Kosh Explorer (Spec 83 §4.1).
//!
//! Drawn on a 16×16 coordinate grid with a 1.5 px stroke (scaled proportionally) using pure GPUI
//! `PathBuilder` + `canvas` — zero icon fonts, zero image files, zero extra crates, and identical
//! crispness on macOS Retina and Windows 125%–200% scaling.

use std::f32::consts::TAU;

use gpui::{
    Bounds, Hsla, IntoElement, PathBuilder, Pixels, Point, Styled, Window, canvas, point, px, size,
};
use kosh_core::fsys::Kind;

/// Every icon in Kosh Explorer's 16×16 stroke family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Icon {
    // Toolbar & navigation
    Plus,
    Menu,
    Back,
    Forward,
    Up,
    ListView,
    ColumnsView,
    Split,
    Search,
    X,
    ChevronRight,
    Play,
    Pause,
    Eye,
    Terminal,
    Undo,
    Palette,
    Edit,
    Trash,
    Check,
    // Row kinds
    Folder,
    Drive,
    Cloud,
    Image,
    Film,
    Music,
    Doc,
    Archive,
    Code,
    Symlink,
    File,
}

impl Icon {
    pub const ALL: &'static [Icon] = &[
        Icon::Plus,
        Icon::Menu,
        Icon::Back,
        Icon::Forward,
        Icon::Up,
        Icon::ListView,
        Icon::ColumnsView,
        Icon::Split,
        Icon::Search,
        Icon::X,
        Icon::ChevronRight,
        Icon::Play,
        Icon::Pause,
        Icon::Eye,
        Icon::Terminal,
        Icon::Undo,
        Icon::Palette,
        Icon::Edit,
        Icon::Trash,
        Icon::Check,
        Icon::Folder,
        Icon::Drive,
        Icon::Cloud,
        Icon::Image,
        Icon::Film,
        Icon::Music,
        Icon::Doc,
        Icon::Archive,
        Icon::Code,
        Icon::Symlink,
        Icon::File,
    ];
}

/// Maps a row's true OS kind and lowercase real extension (never fooled by bidi overrides: F17)
/// to its monochrome vector kind icon.
pub fn kind_icon_for(kind: Kind, to_folder: bool, cloud_only: bool, ext: Option<&str>) -> Icon {
    if cloud_only {
        return Icon::Cloud;
    }
    if kind == Kind::Link && !to_folder {
        return Icon::Symlink;
    }
    if kind == Kind::Folder || to_folder {
        return Icon::Folder;
    }
    match ext {
        Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "heic" | "tiff" | "ico") => {
            Icon::Image
        }
        Some("mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v") => Icon::Film,
        Some("mp3" | "flac" | "wav" | "aac" | "m4a" | "ogg" | "opus") => Icon::Music,
        Some("zip" | "tar" | "tar.gz" | "tgz" | "7z" | "rar" | "gz" | "xz" | "zst") => {
            Icon::Archive
        }
        Some(
            "rs" | "kt" | "kts" | "java" | "js" | "mjs" | "ts" | "tsx" | "jsx" | "py" | "go" | "c"
            | "cc" | "cpp" | "h" | "hpp" | "m" | "mm" | "swift" | "sh" | "ps1" | "toml" | "json"
            | "yaml" | "yml" | "xml" | "html" | "css" | "sql" | "gradle",
        ) => Icon::Code,
        Some(
            "pdf" | "doc" | "docx" | "txt" | "md" | "rtf" | "odt" | "xls" | "xlsx" | "csv" | "ppt"
            | "pptx",
        ) => Icon::Doc,
        _ => Icon::File,
    }
}

/// Renders a crisp vector icon at `size_px` in the given monochrome `color`.
pub fn icon(which: Icon, size_px: f32, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let side = f32::from(bounds.size.width).min(f32::from(bounds.size.height));
            if side <= 1.0 {
                return;
            }
            let scale = side / 16.0;
            let origin = point(
                bounds.origin.x + (bounds.size.width - px(side)) * 0.5,
                bounds.origin.y + (bounds.size.height - px(side)) * 0.5,
            );
            let mut pen = Pen {
                origin,
                scale,
                stroke: (1.5 * scale).max(1.0),
                color,
                window,
            };
            draw(&mut pen, which);
        },
    )
    .w(px(size_px))
    .h(px(size_px))
    .flex_none()
}

struct Pen<'a> {
    origin: Point<Pixels>,
    scale: f32,
    stroke: f32,
    color: Hsla,
    window: &'a mut Window,
}

impl Pen<'_> {
    fn pt(&self, x: f32, y: f32) -> Point<Pixels> {
        point(self.origin.x + px(x * self.scale), self.origin.y + px(y * self.scale))
    }

    fn stroke_open(&mut self, pts: &[(f32, f32)]) {
        if pts.len() < 2 {
            return;
        }
        let mut b = PathBuilder::stroke(px(self.stroke));
        b.move_to(self.pt(pts[0].0, pts[0].1));
        for &(x, y) in &pts[1..] {
            b.line_to(self.pt(x, y));
        }
        if let Ok(path) = b.build() {
            self.window.paint_path(path, self.color);
        }
    }

    fn stroke_closed(&mut self, pts: &[(f32, f32)]) {
        if pts.len() < 3 {
            return;
        }
        let mut b = PathBuilder::stroke(px(self.stroke));
        b.move_to(self.pt(pts[0].0, pts[0].1));
        for &(x, y) in &pts[1..] {
            b.line_to(self.pt(x, y));
        }
        b.close();
        if let Ok(path) = b.build() {
            self.window.paint_path(path, self.color);
        }
    }

    fn fill_poly(&mut self, pts: &[(f32, f32)]) {
        if pts.len() < 3 {
            return;
        }
        let mut b = PathBuilder::fill();
        b.move_to(self.pt(pts[0].0, pts[0].1));
        for &(x, y) in &pts[1..] {
            b.line_to(self.pt(x, y));
        }
        b.close();
        if let Ok(path) = b.build() {
            self.window.paint_path(path, self.color);
        }
    }

    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.stroke_closed(&[(x, y), (x + w, y), (x + w, y + h), (x, y + h)]);
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32) {
        let segs = 20;
        let mut pts = Vec::with_capacity(segs);
        for i in 0..segs {
            let a = (i as f32 / segs as f32) * TAU;
            pts.push((cx + r * a.cos(), cy + r * a.sin()));
        }
        self.stroke_closed(&pts);
    }

    fn dot(&mut self, cx: f32, cy: f32, r: f32) {
        let d = (r * 2.0 * self.scale).max(1.5);
        self.window.paint_quad(gpui::fill(
            Bounds::new(self.pt(cx - r, cy - r), size(px(d), px(d))),
            self.color,
        ));
    }
}

fn draw(p: &mut Pen<'_>, which: Icon) {
    match which {
        Icon::Plus => {
            p.stroke_open(&[(8.0, 3.0), (8.0, 13.0)]);
            p.stroke_open(&[(3.0, 8.0), (13.0, 8.0)]);
        }
        Icon::Menu => {
            p.stroke_open(&[(2.5, 4.0), (13.5, 4.0)]);
            p.stroke_open(&[(2.5, 8.0), (13.5, 8.0)]);
            p.stroke_open(&[(2.5, 12.0), (13.5, 12.0)]);
        }
        Icon::Back => {
            p.stroke_open(&[(13.0, 8.0), (3.5, 8.0)]);
            p.stroke_open(&[(7.5, 4.0), (3.5, 8.0), (7.5, 12.0)]);
        }
        Icon::Forward => {
            p.stroke_open(&[(3.0, 8.0), (12.5, 8.0)]);
            p.stroke_open(&[(8.5, 4.0), (12.5, 8.0), (8.5, 12.0)]);
        }
        Icon::Up => {
            p.stroke_open(&[(8.0, 13.0), (8.0, 3.5)]);
            p.stroke_open(&[(4.0, 7.5), (8.0, 3.5), (12.0, 7.5)]);
        }
        Icon::ListView => {
            p.stroke_open(&[(3.0, 4.0), (13.0, 4.0)]);
            p.stroke_open(&[(3.0, 8.0), (13.0, 8.0)]);
            p.stroke_open(&[(3.0, 12.0), (13.0, 12.0)]);
        }
        Icon::ColumnsView => {
            p.rect(2.0, 2.5, 12.0, 11.0);
            p.stroke_open(&[(6.0, 2.5), (6.0, 13.5)]);
            p.stroke_open(&[(10.0, 2.5), (10.0, 13.5)]);
        }
        Icon::Split => {
            p.rect(2.0, 2.5, 12.0, 11.0);
            p.stroke_open(&[(8.0, 2.5), (8.0, 13.5)]);
        }
        Icon::Search => {
            p.circle(7.0, 7.0, 4.2);
            p.stroke_open(&[(10.2, 10.2), (13.5, 13.5)]);
        }
        Icon::X => {
            p.stroke_open(&[(4.0, 4.0), (12.0, 12.0)]);
            p.stroke_open(&[(12.0, 4.0), (4.0, 12.0)]);
        }
        Icon::ChevronRight => {
            p.stroke_open(&[(6.0, 4.0), (10.0, 8.0), (6.0, 12.0)]);
        }
        Icon::Play => {
            p.fill_poly(&[(5.0, 3.5), (12.5, 8.0), (5.0, 12.5)]);
        }
        Icon::Pause => {
            p.stroke_open(&[(5.5, 3.5), (5.5, 12.5)]);
            p.stroke_open(&[(10.5, 3.5), (10.5, 12.5)]);
        }
        Icon::Eye => {
            p.stroke_open(&[
                (1.8, 8.0),
                (4.2, 4.8),
                (8.0, 3.6),
                (11.8, 4.8),
                (14.2, 8.0),
                (11.8, 11.2),
                (8.0, 12.4),
                (4.2, 11.2),
                (1.8, 8.0),
            ]);
            p.circle(8.0, 8.0, 2.0);
        }
        Icon::Terminal => {
            p.rect(2.0, 2.5, 12.0, 11.0);
            p.stroke_open(&[(4.5, 6.0), (7.0, 8.0), (4.5, 10.0)]);
            p.stroke_open(&[(8.5, 10.0), (11.5, 10.0)]);
        }
        Icon::Undo => {
            p.stroke_open(&[(5.5, 3.5), (2.8, 6.2), (5.5, 8.9)]);
            p.stroke_open(&[(2.8, 6.2), (10.0, 6.2), (12.5, 7.6), (12.5, 11.2), (10.0, 12.6), (5.0, 12.6)]);
        }
        Icon::Palette => {
            p.rect(2.0, 2.5, 12.0, 11.0);
            p.stroke_open(&[(2.0, 6.0), (14.0, 6.0)]);
            p.stroke_open(&[(4.5, 9.0), (9.5, 9.0)]);
            p.stroke_open(&[(4.5, 11.4), (7.5, 11.4)]);
        }
        Icon::Edit => {
            p.stroke_open(&[(9.8, 3.2), (12.8, 6.2), (6.0, 13.0), (2.8, 13.2), (3.0, 10.0), (9.8, 3.2)]);
        }
        Icon::Trash => {
            p.stroke_open(&[(2.5, 4.2), (13.5, 4.2)]);
            p.stroke_open(&[(6.0, 4.2), (6.0, 2.5), (10.0, 2.5), (10.0, 4.2)]);
            p.stroke_open(&[(4.0, 4.2), (4.5, 13.5), (11.5, 13.5), (12.0, 4.2)]);
            p.stroke_open(&[(6.8, 6.8), (6.8, 11.0)]);
            p.stroke_open(&[(9.2, 6.8), (9.2, 11.0)]);
        }
        Icon::Check => {
            p.stroke_open(&[(3.0, 8.5), (6.5, 12.0), (13.0, 4.5)]);
        }
        Icon::Folder => {
            p.stroke_closed(&[
                (2.0, 4.0),
                (6.2, 4.0),
                (7.6, 5.6),
                (14.0, 5.6),
                (14.0, 12.8),
                (2.0, 12.8),
            ]);
        }
        Icon::Drive => {
            p.rect(2.0, 4.5, 12.0, 7.5);
            p.stroke_open(&[(2.0, 8.8), (14.0, 8.8)]);
            p.dot(11.6, 10.4, 0.7);
        }
        Icon::Cloud => {
            p.stroke_closed(&[
                (4.0, 12.0),
                (2.5, 10.8),
                (2.5, 8.6),
                (4.5, 7.4),
                (5.8, 4.8),
                (8.8, 4.2),
                (11.2, 5.8),
                (11.8, 7.6),
                (13.6, 8.8),
                (13.6, 10.8),
                (12.0, 12.0),
            ]);
        }
        Icon::Image => {
            p.rect(2.0, 3.0, 12.0, 10.0);
            p.dot(5.5, 6.2, 0.9);
            p.stroke_open(&[(2.5, 11.5), (6.0, 8.5), (8.6, 10.5), (11.2, 7.8), (13.6, 10.5)]);
        }
        Icon::Film => {
            p.rect(2.0, 3.0, 12.0, 10.0);
            p.fill_poly(&[(6.5, 5.8), (10.5, 8.0), (6.5, 10.2)]);
        }
        Icon::Music => {
            p.stroke_open(&[(6.0, 11.2), (6.0, 4.0), (12.5, 2.8), (12.5, 10.0)]);
            p.circle(4.6, 11.5, 1.8);
            p.circle(11.1, 10.3, 1.8);
        }
        Icon::Doc => {
            p.stroke_closed(&[(3.5, 2.0), (9.8, 2.0), (12.5, 4.8), (12.5, 14.0), (3.5, 14.0)]);
            p.stroke_open(&[(9.8, 2.0), (9.8, 4.8), (12.5, 4.8)]);
            p.stroke_open(&[(5.5, 8.0), (10.5, 8.0)]);
            p.stroke_open(&[(5.5, 10.8), (9.2, 10.8)]);
        }
        Icon::Archive => {
            p.rect(2.2, 3.0, 11.6, 3.2);
            p.stroke_open(&[(3.2, 6.2), (3.2, 13.0), (12.8, 13.0), (12.8, 6.2)]);
            p.stroke_open(&[(6.5, 9.0), (9.5, 9.0)]);
        }
        Icon::Code => {
            p.stroke_open(&[(5.8, 4.5), (2.5, 8.0), (5.8, 11.5)]);
            p.stroke_open(&[(10.2, 4.5), (13.5, 8.0), (10.2, 11.5)]);
        }
        Icon::Symlink => {
            p.rect(2.2, 2.5, 11.6, 11.0);
            p.stroke_open(&[(5.5, 10.5), (10.8, 5.2)]);
            p.stroke_open(&[(7.0, 5.2), (10.8, 5.2), (10.8, 9.0)]);
        }
        Icon::File => {
            p.stroke_closed(&[(3.5, 2.0), (9.8, 2.0), (12.5, 4.8), (12.5, 14.0), (3.5, 14.0)]);
            p.stroke_open(&[(9.8, 2.0), (9.8, 4.8), (12.5, 4.8)]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_icons_cover_every_category_and_resist_bidi_spoofing() {
        assert_eq!(kind_icon_for(Kind::Folder, true, false, None), Icon::Folder);
        assert_eq!(kind_icon_for(Kind::Link, false, false, Some("txt")), Icon::Symlink);
        assert_eq!(kind_icon_for(Kind::File, false, true, Some("mp4")), Icon::Cloud);
        assert_eq!(kind_icon_for(Kind::File, false, false, Some("png")), Icon::Image);
        assert_eq!(kind_icon_for(Kind::File, false, false, Some("mkv")), Icon::Film);
        assert_eq!(kind_icon_for(Kind::File, false, false, Some("flac")), Icon::Music);
        assert_eq!(kind_icon_for(Kind::File, false, false, Some("zip")), Icon::Archive);
        assert_eq!(kind_icon_for(Kind::File, false, false, Some("rs")), Icon::Code);
        assert_eq!(kind_icon_for(Kind::File, false, false, Some("pdf")), Icon::Doc);
        assert_eq!(kind_icon_for(Kind::File, false, false, Some("exe")), Icon::File);
        assert_eq!(Icon::ALL.len(), 31);
    }
}
