// The palette and drawing order follow ThemePalette.cs and MainWindow.ApplyStoneTheme.
use gpui::{
    AnyView, App, Div, FontWeight, Hsla, Pixels, TextStyle, Window, div, prelude::*, px, rgb, svg,
};

// GPUI 0.3 leaves this preference unset on both desktop backends.
#[cfg(windows)]
pub fn initialize_motion(cx: &mut App) {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };
    let mut animate = windows::core::BOOL::default();
    // SAFETY: this action writes a BOOL to the supplied live output pointer.
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut animate).cast()),
            Default::default(),
        )
    };
    if result.is_ok() {
        cx.set_reduce_motion(!animate.as_bool());
    }
}

#[cfg(target_os = "linux")]
pub fn initialize_motion(cx: &mut App) {
    use ashpd::desktop::settings::{ReducedMotion, Settings};
    use futures_util::StreamExt;
    cx.spawn(async move |cx| {
        let Ok(settings) = Settings::new().await else {
            return;
        };
        let changes = settings.receive_reduced_motion_changed().await;
        let reduced = match settings.reduced_motion().await {
            Ok(value) => value == ReducedMotion::ReducedMotion,
            // Older portals may only expose the desktop's animation setting.
            Err(_) => settings
                .read::<bool>("org.gnome.desktop.interface", "enable-animations")
                .await
                .is_ok_and(|enabled| !enabled),
        };
        cx.update(|cx| cx.set_reduce_motion(reduced));
        if let Ok(mut changes) = changes {
            while let Some(value) = changes.next().await {
                cx.update(|cx| cx.set_reduce_motion(value == ReducedMotion::ReducedMotion));
            }
        }
    })
    .detach();
}

// Follow App.xaml in every environment with the reference families installed.
// We do not redistribute Windows fonts. Noto and the SVGs below cover systems
// where those families are absent.
struct Fonts {
    display: &'static str,
    body: &'static str,
    icons: Option<&'static str>,
}

impl Fonts {
    fn choose(has: impl Fn(&str) -> bool) -> Self {
        Self {
            display: ["Sitka Heading", "Georgia"]
                .into_iter()
                .find(|f| has(f))
                .unwrap_or("Noto Serif"),
            body: if has("Segoe UI") {
                "Segoe UI"
            } else {
                "Noto Sans"
            },
            icons: ["Segoe Fluent Icons", "Segoe MDL2 Assets"]
                .into_iter()
                .find(|f| has(f)),
        }
    }
}

static FONTS: std::sync::OnceLock<Fonts> = std::sync::OnceLock::new();
pub fn initialize_fonts(cx: &gpui::App) {
    FONTS.get_or_init(|| {
        let installed = cx.text_system().all_font_names();
        Fonts::choose(|family| {
            installed
                .iter()
                .any(|name| name.eq_ignore_ascii_case(family))
        })
    });
}

#[derive(Clone, Copy)]
pub enum DesktopFont {
    Display,
    Body,
}
impl From<DesktopFont> for gpui::SharedString {
    fn from(font: DesktopFont) -> Self {
        let fonts = FONTS
            .get()
            .expect("initialize desktop fonts before opening windows");
        match font {
            DesktopFont::Display => fonts.display,
            DesktopFont::Body => fonts.body,
        }
        .into()
    }
}
pub const DISPLAY_FONT: DesktopFont = DesktopFont::Display;
pub const BODY_FONT: DesktopFont = DesktopFont::Body;

/// A focus border would reflow adjacent buttons when their width is automatic.
pub(crate) fn keyboard_focus(
    color: Hsla,
) -> impl FnOnce(gpui::StyleRefinement) -> gpui::StyleRefinement {
    move |style| {
        style.shadow(vec![
            gpui::BoxShadow::new(px(0.), px(0.), color).spread_radius(px(2.)),
        ])
    }
}

pub(crate) fn blurred_artwork(
    image: image::DynamicImage,
    width: u32,
    height: u32,
    sigma: f32,
) -> image::RgbaImage {
    // WPF filters premultiplied Pbgra32. Filtering straight channels makes
    // transparent black bleed into the colour, then the GPU applies alpha
    // a second time at the edge of a cutout or logo.
    if !image.color().has_alpha() {
        return image
            .resize(width, height, image::imageops::FilterType::Triangle)
            .blur(sigma)
            .into_rgba8();
    }
    let mut pixels = image.into_rgba8();
    for image::Rgba([r, g, b, a]) in pixels.pixels_mut() {
        if *a < 255 {
            for channel in [r, g, b] {
                *channel = ((u16::from(*channel) * u16::from(*a) + 127) / 255) as u8;
            }
        }
    }
    let mut pixels = image::DynamicImage::ImageRgba8(pixels)
        .resize(width, height, image::imageops::FilterType::Triangle)
        .blur(sigma)
        .into_rgba8();
    // The GPUI upload converts straight RGBA to straight BGRA.
    for image::Rgba([r, g, b, a]) in pixels.pixels_mut() {
        let alpha = u32::from(*a);
        if (1..255).contains(&alpha) {
            for channel in [r, g, b] {
                *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    pixels
}

#[test]
fn blur_preserves_the_colour_of_a_translucent_edge() {
    let input = image::RgbaImage::from_fn(320, 64, |x, _| {
        if x < 160 {
            image::Rgba([255, 0, 0, 255])
        } else {
            image::Rgba([0, 0, 0, 0])
        }
    });
    let output = blurred_artwork(input.into(), 160, 640, 5.5);
    let [red, green, blue, alpha] = output.get_pixel(80, 16).0;
    assert!((50..200).contains(&alpha));
    assert_eq!([blue, green, red], [0, 0, 255]);
}

pub(crate) fn display_style() -> TextStyle {
    TextStyle {
        font_family: DISPLAY_FONT.into(),
        font_weight: FontWeight::SEMIBOLD,
        ..Default::default()
    }
}

/// The baseline GPUI paints inside a semibold display line, in DIPs.
/// Use the same shaped metrics for the sidebar, page titles and Home.
pub(crate) fn display_baseline(window: &Window, size: f32, height: f32) -> Pixels {
    // Use the line metrics that GPUI paints. The raw font descent can be
    // negative, whereas the shaped line reports a positive distance.
    let style = display_style();
    let sample = "BlackPearl";
    let line =
        window
            .text_system()
            .layout_line(sample, px(size), &[style.to_run(sample.len())], None);
    (px(height) + line.ascent - line.descent) / 2.
}

#[test]
fn desktop_font_fallbacks_follow_the_xaml_order() {
    let win11 = Fonts::choose(|_| true);
    assert_eq!(
        (win11.display, win11.body, win11.icons),
        ("Sitka Heading", "Segoe UI", Some("Segoe Fluent Icons"))
    );
    let legacy = Fonts::choose(|n| matches!(n, "Georgia" | "Segoe MDL2 Assets"));
    assert_eq!(
        (legacy.display, legacy.icons),
        ("Georgia", Some("Segoe MDL2 Assets"))
    );
    let fallback = Fonts::choose(|_| false);
    assert_eq!(
        (fallback.display, fallback.body, fallback.icons),
        ("Noto Serif", "Noto Sans", None)
    );
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Theme {
    pub canvas: Hsla,
    pub surface: Hsla,
    pub elevated: Hsla,
    pub ink: Hsla,
    pub muted: Hsla,
    pub line: Hsla,
    pub accent: Hsla,
    pub accent_ink: Hsla,
    pub hover: Hsla,
    pub accent_soft: Hsla,
    pub success: Hsla,
    pub danger: Hsla,
    pub well: Hsla,
    pub light: bool,
}

impl Theme {
    pub fn new(id: &str, light: bool) -> Self {
        let values = match (id, light) {
            ("sage", false) => [
                0x0F1311, 0x151A17, 0x1E2420, 0xEAF0EB, 0x9BA89F, 0x28302B, 0x9FD4A8, 0x0E2A15,
                0x252C27, 0x1F3324, 0x6CC3D9, 0xF07A6E,
            ],
            ("sage", true) => [
                0xE3EAE3, 0xEDF2ED, 0xD6DFD7, 0x17211A, 0x526157, 0xC9D5CB, 0x3E7A4C, 0xFFFFFF,
                0xDAE3DB, 0xCFE5D3, 0x1C6E8A, 0xB23A33,
            ],
            ("dusk", false) => [
                0x12111A, 0x1A1824, 0x242131, 0xEFECF5, 0xA29DB3, 0x2E2A3D, 0xFFB38A, 0x331300,
                0x2B2839, 0x3A2A2E, 0x6CCB9A, 0xFF6B81,
            ],
            ("dusk", true) => [
                0xE5E1EB, 0xEFECF3, 0xD9D4E2, 0x1D1828, 0x5A5468, 0xCEC8D9, 0xA64B1E, 0xFFFFFF,
                0xDCD7E4, 0xEDD5CB, 0x23784F, 0xB32D4A,
            ],
            ("olive-copper", false) => [
                0x10110D, 0x171913, 0x21231B, 0xEEEEE4, 0xA0A28F, 0x2C2F24, 0xE09A5C, 0x2A1300,
                0x282B21, 0x362A1C, 0x8BC46A, 0xEE6B5F,
            ],
            ("olive-copper", true) => [
                0xE3E3D5, 0xEDEDE2, 0xD7D8C6, 0x1E2016, 0x565946, 0xCBCDB8, 0x95501A, 0xFFFFFF,
                0xDADBCB, 0xE8D6C0, 0x3D7A22, 0xB23A2E,
            ],
            ("ember", false) => [
                0x14100E, 0x1C1714, 0x27201C, 0xF4ECE6, 0xAE9F94, 0x332A24, 0xFF8A5B, 0x2E0E00,
                0x2F2722, 0x3D2318, 0x7CC48A, 0xFF5D73,
            ],
            ("ember", true) => [
                0xE8DED3, 0xF2EBE3, 0xDED2C4, 0x2A1D15, 0x64554A, 0xD3C5B5, 0xA9441A, 0xFFF6F0,
                0xE0D5C8, 0xEBCFBF, 0x2C7A45, 0xB3243F,
            ],
            ("lagoon", false) => [
                0x0B1214, 0x10191C, 0x172327, 0xE6F2F1, 0x8CA5A5, 0x1F2E32, 0x3DD6C4, 0x002A25,
                0x1C2B2F, 0x123430, 0x9ACD5A, 0xF2706A,
            ],
            ("lagoon", true) => [
                0xDFEAE8, 0xEAF2F0, 0xD2E0DD, 0x10201F, 0x4A6260, 0xC5D6D3, 0x0B7F73, 0xFFFFFF,
                0xD7E4E1, 0xC8E8E2, 0x3F7414, 0xC83C3C,
            ],
            ("projector", false) => [
                0x12100D, 0x1A1714, 0x24201B, 0xF3EEE6, 0xA89E90, 0x2E2923, 0xF2B544, 0x2A1A00,
                0x2B2620, 0x3A2C14, 0x6CC08B, 0xF06A5E,
            ],
            ("projector", true) => [
                0xEDE5D8, 0xF5EFE5, 0xE2D8C8, 0x221D16, 0x625748, 0xD8CCB9, 0x9E5800, 0xFFFFFF,
                0xE5DBCC, 0xF0DDBF, 0x2E7D4F, 0xB53A33,
            ],
            _ => return Self::new("sage", light),
        };
        let mut well = rgb(values[0]);
        let factor = if light { 0.94 } else { 0.68 };
        well.r *= factor;
        well.g *= factor;
        well.b *= factor;
        let [
            canvas,
            surface,
            elevated,
            ink,
            muted,
            line,
            accent,
            accent_ink,
            hover,
            accent_soft,
            success,
            danger,
        ] = values.map(|v| Hsla::from(rgb(v)));
        Self {
            canvas,
            surface,
            elevated,
            ink,
            muted,
            line,
            accent,
            accent_ink,
            hover,
            accent_soft,
            success,
            danger,
            well: well.into(),
            light,
        }
    }
}

// Segoe's private codepoints are not mapped by desktop Linux fonts. Keep the
// original glyph identifiers so actions stay aligned across both renderers.
pub fn icon(code: u32, size: f32, color: Hsla) -> Div {
    let base = div()
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .text_color(color);
    if let Some(family) = FONTS.get().and_then(|f| f.icons) {
        return base
            .font_family(family)
            .text_size(px(size))
            .line_height(px(size))
            .child(char::from_u32(code).unwrap_or_default().to_string());
    }
    let path = match code {
        0xe8ea => "M7 2h10q1 0 1 1v18q0 1-1 1H7q-1 0-1-1V3q0-1 1-1M10 5h4M11 19h2",
        0xe7f4 => "M2 4h20v14H2zM9 21h6M10 18v3M14 18v3M6 13V9m4 4V7m4 6v-3m4 3V6",
        0xe90c | 0xe700 => "M3 5h18M3 12h18M3 19h18",
        0xe72e => "M4 10h16v12H4zM7 10V7a5 5 0 1 1 10 0v3M12 15v2",
        0xe785 => "M4 10h16v12H4zM7 10V7a5 5 0 1 1 10 0M12 15v2",
        0xe790 => {
            "M12 2C6 2 2 6 2 12s4 10 10 10a2 2 0 0 0 2-2c0-1-2-2-2-4s2-2 4-2h3c2 0 3-1 3-3 0-5-4-9-10-9zM7 10a1 1 0 1 0 0-2 1 1 0 0 0 0 2M12 7a1 1 0 1 0 0-2 1 1 0 0 0 0 2M17 10a1 1 0 1 0 0-2 1 1 0 0 0 0 2"
        }
        0xe896 => "M12 2v13m-5-5 5 5 5-5M4 14v6h16v-6",
        0xe80f => "M2 11 12 2l10 9M5 9v12h5v-7h4v7h5V9",
        0xe722 => "M2 7h5l2-3h6l2 3h5v13H2zM16 13a4 4 0 1 1-8 0 4 4 0 1 1 8 0",
        0xe721 => "M17 10a7.5 7.5 0 1 1-15 0 7.5 7.5 0 1 1 15 0m-2 5 7 7",
        0xe8f1 => "M2 2h8v8H2zM14 2h8v8h-8zM2 14h8v8H2zM14 14h8v8h-8z",
        0xe8fd => "M3 5h18M3 11h12M3 17h9M17 14v8l6-4z",
        0xe716 => {
            "M13 7a4 4 0 1 1-8 0 4 4 0 1 1 8 0M2 21v-2a7 6 0 0 1 14 0v2M16 3a4 4 0 0 1 0 8M17 14q5 1 5 7"
        }
        0xe77b => "M16 7a4 4 0 1 1-8 0 4 4 0 1 1 8 0M4 21a8 7 0 1 1 16 0",
        0xe713 => {
            "M9 4l1-2h4l1 2 2 1 3-.2 2 4-2 2v2l2 2-2 4-3-.2-2 1-1 2h-4l-1-2-2-1-3 .2-2-4 2-2v-2l-2-2 2-4 3 .2zM15.5 12a3.5 3.5 0 1 1-7 0 3.5 3.5 0 1 1 7 0"
        }
        0xe710 => "M2 12h20M12 2v20",
        0xe921 => "M1 12h22",
        0xe922 => "M2 2h20v20H2z",
        0xe923 => "M6 6V2h16v16h-4M2 6h16v16H2z",
        0xe8bb | 0xe711 => "M2 2l20 20M22 2 2 22",
        0xe72b => "M2 12h20M11 3l-9 9 9 9",
        0xe70d => "M3 8l9 9 9-9",
        0xe70e => "M3 16l9-9 9 9",
        0xe76b => "M16 3l-9 9 9 9",
        0xe76c => "M8 3l9 9-9 9",
        0xe892 => "M4 4v16M20 4v16L6 12z",
        0xe893 => "M20 4v16M4 4v16l14-8z",
        0xf5b0 | 0xe768 => "M5 2l16 10L5 22z",
        0xf8ae | 0xe769 => "M7 3v18M17 3v18",
        0xee95 => "M4 4h16v16H4z",
        0xe8b1 => "M2 6h4c5 0 6 12 12 12h4l-4-4m4 4-4 4M2 18h4l3-3M15 7l3-1h4l-4-4m4 4-4 4",
        0xe8ee => "M4 11V8q0-3 3-3h13l-3-3m3 3-3 3M20 13v3q0 3-3 3H4l3-3m-3 3 3 3",
        0xe8ed => "M3 11V8q0-4 4-4h13l-3-3m3 3-3 3M21 13v3q0 4-4 4H4l3-3m-3 3 3 3M10 10l2-2v8",
        0xe7f6 | 0xe8d6 => {
            "M9 18V5l12-3v14M9 18a3.5 3 0 1 1-7 0 3.5 3 0 1 1 7 0M21 16a3.5 3 0 1 1-7 0 3.5 3 0 1 1 7 0"
        }
        0xe7f0 => "M2 4h20v16H2zM5 13h4m3 0h7M5 16h8m3 0h3",
        0xe74f => "M2 9h4l6-6v18l-6-6H2zM16 9l6 6m0-6-6 6",
        0xe992 => "M2 9h4l5-5v16l-5-5H2z",
        0xe993 => "M2 9h4l5-5v16l-5-5H2zM14 9q3 3 0 6",
        0xe994 | 0xe767 => "M2 9h4l5-5v16l-5-5H2zM14 9q3 3 0 6M17 6q5 6 0 12",
        0xe995 => "M1 9h4l5-5v16l-5-5H1zM13 9q3 3 0 6M16 6q5 6 0 12M19 3q7 9 0 18",
        0xe8a7 => "M2 3h20v18H2zM11 11h8v7h-8z",
        0xe740 => "M2 9V2h7M15 2h7v7M2 15v7h7M15 22h7v-7",
        0xe73f => "M9 2v7H2M22 9h-7V2M2 15h7v7M15 22v-7h7",
        0xe73e => "M2 12l6 6L22 4",
        0xe8e5 | 0xe8b7 => "M2 19V4h7l3 3h9v4M2 19l3-8h18l-3 8z",
        0xe778 => "M2 15q10-9 20 0v4l-5 1-1-4q-4-2-8 0l-1 4-5-1z",
        0xec54 => {
            "M9 5a3 3 0 0 1 6 0v5M9 10v2a3 3 0 0 0 4 3M5 10v2a7 7 0 0 0 10 6M19 10v2q0 2-1 3M12 19v3M2 2l20 20"
        }
        0xe720 => "M9 5a3 3 0 0 1 6 0v7a3 3 0 0 1-6 0zM5 10v2a7 7 0 0 0 14 0v-2M12 19v3",
        0xe95b => "M3 14v-3a9 9 0 0 1 18 0v6q0 5-7 5M3 12h4v7H3zM21 12h-4v7h4z",
        0xe71b | 0xe8c8 => "M8 8h13v13H8zM4 16H2V2h14v2",
        0xe714 => "M2 5h14v14H2zM16 10l6-4v12l-6-4",
        0xe72c => "M4 10a8 8 0 1 1 1 7M4 4v6h6",
        0xe946 => "M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0M12 11v6M12 7v.5",
        0xe916 => "M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0M12 6v7l4 2",
        0xe8ec => "M2 3h9l11 11-8 8L2 10zM6 7h1",
        0xe787 => "M3 5h18v16H3zM3 10h18M8 2v5M16 2v5",
        0xe734 => "M12 2l3 7h7l-5 5 2 8-7-4-7 4 2-8-5-5h7z",
        0xe7b3 => "M1 12q11-15 22 0-11 15-22 0M15 12a3 3 0 1 1-6 0 3 3 0 1 1 6 0",
        0xe74d => "M3 5h18M9 5V2h6v3M5 5l1 16h12l1-16M10 10v6M14 10v6",
        0xe70f => "M3 21l5-1L21 7l-4-4L4 16zM14 6l4 4",
        _ => "M3 12h1M11 12h1M19 12h1",
    };
    let width = if matches!(code, 0xe712 | 0xf8ae) {
        3.0
    } else {
        1.6
    };
    let data = format!(
        r#"<svg width="24" height="24" xmlns="http://www.w3.org/2000/svg"><path d="{path}" stroke="white" stroke-width="{width}" fill="none" stroke-linecap="round" stroke-linejoin="round"/></svg>"#
    );
    base.child(svg().data(data.as_bytes()).size_full().text_color(color))
}

// App.xaml's PebbleTemplate overlays the accent mask, dome and input tint
// in that order. GPUI gradients have two stops. Composite their end colours
// and use an inset shadow for the thin upper highlight from Stone.cs.
impl Theme {
    fn dome(self, lit: bool, pressed: bool, tint: f32) -> gpui::Background {
        use gpui::{linear_color_stop, linear_gradient, rgba};
        let base = if self.light {
            self.surface.blend(gpui::white().opacity(0.55))
        } else {
            self.elevated
        };
        let (top, bottom) = match (self.light, pressed) {
            (false, false) => (0xffffff14, 0x0000001f),
            (false, true) => (0x00000024, 0xffffff0a),
            (true, false) => (0xffffffb3, 0x1e281e0f),
            (true, true) => (0x1e281e14, 0xffffff80),
        };
        let color = |mask, overlay| {
            let fill = if lit {
                base.blend(self.accent.opacity(mask))
            } else {
                base
            };
            fill.blend(rgba(overlay).into())
                .blend(self.ink.opacity(tint))
        };
        linear_gradient(
            180.,
            linear_color_stop(color(0.24, top), 0.),
            linear_color_stop(color(0.12, bottom), 1.),
        )
    }

    fn shade(self, blur: f32, drop: f32, opacity: f32) -> Vec<gpui::BoxShadow> {
        let opacity = if self.light { opacity * 0.5 } else { opacity };
        vec![
            gpui::BoxShadow::new(px(0.), px(drop), gpui::black().opacity(opacity))
                .blur_radius(px(blur)),
            gpui::BoxShadow::new(
                px(0.),
                px(1.),
                gpui::white().opacity(if self.light { 0.9 } else { 0.12 }),
            )
            .inset(),
        ]
    }

    pub fn slab(self) -> Vec<gpui::BoxShadow> {
        self.shade(30., 10., 0.3)
    }

    pub fn poster(self) -> Vec<gpui::BoxShadow> {
        self.shade(16., 7., 0.4)
    }

    pub fn pebble(
        self,
        lit: bool,
        enabled: bool,
    ) -> impl FnOnce(gpui::Stateful<Div>) -> gpui::Stateful<Div> {
        move |button| {
            let button = button
                .rounded(px(16.))
                .text_color(self.ink)
                .when(lit, |b| b.font_weight(gpui::FontWeight::SEMIBOLD))
                .bg(self.dome(lit, false, 0.));
            if !enabled {
                return button;
            }
            button
                .shadow(self.shade(16., 4., 0.28))
                .hover(move |s| s.bg(self.dome(lit, false, 0.06)))
                .active(move |s| {
                    s.opacity(1.)
                        .bg(self.dome(lit, true, 0.1))
                        .shadow(self.shade(6., 1., 0.3))
                })
        }
    }
}

struct Hint(String, Theme);
impl Render for Hint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .bg(self.1.elevated)
            .text_color(self.1.ink)
            .px(px(10.))
            .py(px(6.))
            .rounded(px(8.))
            .shadow_md()
            .max_w(px(340.))
            .text_size(px(12.))
            .child(self.0.clone())
    }
}
pub(crate) fn hint(
    text: impl Into<String>,
    t: Theme,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| Hint(text.clone(), t)).into()
}
