//! Anti-aliased cubic bezier diff ribbons, pixel-resolution overview minimaps,
//! Display P3 color conversion, and Kitty Graphics Protocol encoding.
//!
//! Zero external crate dependencies (`#![deny(unsafe_code)]`).

pub mod cell_connector;
pub mod color;
pub mod curves;
pub mod graph;
pub mod image_diff;
pub mod kitty;
pub mod minimap;
pub mod raster;
pub mod zlib;

pub use cell_connector::{
    build_base_paths, pressure_core_width, pressure_core_width_for_hunks,
    render_cell_connector_frame, render_cell_connector_from_paths, BasePath, CellConnectorFrame,
    CellConnectorSpec, ConnectorCell, Side, WedgeStyle, DEFAULT_MAX_CONNECTOR_CORE_WIDTH,
    MAX_VISIBLE_CONNECTOR_ROUTES, MIN_CONNECTOR_CORE_WIDTH,
};
pub use color::{
    detect_image_colorspace, srgb_to_display_p3, ColorspacePreference, ImageColorspace, Rgb,
    RibbonColors, RibbonPalette, TerminalEnv,
};
pub use curves::{
    geometry_key, kitty_core_cols, kitty_divider_px, ribbons_from_hunks,
    ribbons_from_hunks_and_moves, CellSize, Ribbon, Viewport, CTRL_PROXIMITY_X,
    INACTIVE_MOVE_ALPHA, INTELLIJ_LINE_PX, KITTY_DIVIDER_LINES,
};
pub use graph::{
    compute_graph_layout, graph_geometry_key, render_graph_cells, render_graph_rgba, GraphCommit,
    GraphLayout, GraphPalette, GraphRenderSpec, GraphRow,
};
pub use image_diff::{
    analyze_image_diff, compose_image_diff, compose_image_diff_kitty, decode_bmp,
    decode_image_bytes, decode_image_file, decode_png, detect_format_bytes, detect_format_path,
    is_image_path, sample_aligned, DecodedImage, ImageAnchor, ImageBackdrop, ImageComposeSpec,
    ImageDiffAnalysis, ImageDiffMode, ImageDiffRegion, ImageDiffSpec, ImageFormat,
};
pub use minimap::{
    line_for_pixel_y, marks_from_hunks, render_minimap, MinimapMark, MinimapPalette, MinimapSide,
    MinimapSpec,
};
pub use raster::{render_ribbons, render_ribbons_into, InsertionLineSpec, RenderSpec, RgbaImage};

#[cfg(test)]
mod tests {
    use diffbandit_diff::{compute_hunks, DiffOptions, HunkKind};

    use super::*;

    #[test]
    fn p3_color_conversion_matches_ghostty_matrix() {
        // Pure sRGB red is desaturating into Display P3 (lower R, non-zero G/B).
        let p3_red = srgb_to_display_p3(Rgb::new(255, 0, 0));
        assert_eq!(p3_red, Rgb::new(234, 51, 35));
        // Neutral grays stay neutral.
        assert_eq!(srgb_to_display_p3(Rgb::new(0, 0, 0)), Rgb::new(0, 0, 0));
        assert_eq!(
            srgb_to_display_p3(Rgb::new(255, 255, 255)),
            Rgb::new(255, 255, 255)
        );
        let gray = srgb_to_display_p3(Rgb::new(128, 128, 128));
        assert_eq!(gray, Rgb::new(128, 128, 128));
    }

    #[test]
    fn colorspace_auto_detection() {
        let mac_ghostty = TerminalEnv {
            is_ghostty: true,
            is_macos: true,
            is_ssh: false,
        };
        assert_eq!(
            detect_image_colorspace(ColorspacePreference::Auto, mac_ghostty),
            ImageColorspace::DisplayP3
        );
        assert_eq!(
            detect_image_colorspace(ColorspacePreference::Srgb, mac_ghostty),
            ImageColorspace::Srgb
        );
        let linux_ghostty = TerminalEnv {
            is_ghostty: true,
            is_macos: false,
            is_ssh: false,
        };
        assert_eq!(
            detect_image_colorspace(ColorspacePreference::Auto, linux_ghostty),
            ImageColorspace::Srgb
        );
        let ssh_mac_ghostty = TerminalEnv {
            is_ghostty: true,
            is_macos: true,
            is_ssh: true,
        };
        assert_eq!(
            detect_image_colorspace(ColorspacePreference::Auto, ssh_mac_ghostty),
            ImageColorspace::Srgb
        );
    }

    #[test]
    fn ribbons_and_rasterizer_produce_antialiased_pixels() {
        let left = "a\nb\nc\nd\ne\n";
        let right = "a\nB1\nB2\nc\ne\nf\n";
        let hunks = compute_hunks(left, right, DiffOptions::default());
        let ribbons = ribbons_from_hunks(
            &hunks,
            Viewport {
                left_topline: 1.0,
                right_topline: 1.0,
                rows: 10,
                active_chunk: Some(1),
                mirror: false,
            },
        );
        assert_eq!(ribbons.len(), 3);
        // Active chunk sorts last so its border paints on top.
        assert!(ribbons.last().unwrap().active);
        assert_eq!(ribbons.last().unwrap().chunk, 1);

        let spec = RenderSpec::new(4, 10, CellSize::new(10, 20), RibbonPalette::dark_default());
        let img = render_ribbons(&ribbons, &spec);
        assert_eq!(img.width, 40);
        assert_eq!(img.height, 200);
        // Must contain transparent, partial-alpha (AA), and opaque pixels.
        let mut saw_zero = false;
        let mut saw_partial = false;
        let mut saw_opaque = false;
        for px in img.pixels.chunks_exact(4) {
            match px[3] {
                0 => saw_zero = true,
                255 => saw_opaque = true,
                _ => saw_partial = true,
            }
        }
        assert!(saw_zero && saw_partial && saw_opaque);
    }

    #[test]
    fn minimap_renders_and_hit_tests() {
        let marks = vec![
            MinimapMark {
                kind: HunkKind::Add,
                start_line: 10,
                line_count: 5,
                active: false,
            },
            MinimapMark {
                kind: HunkKind::Change,
                start_line: 50,
                line_count: 8,
                active: true,
            },
            MinimapMark {
                kind: HunkKind::Delete,
                start_line: 90,
                line_count: 2,
                active: false,
            },
        ];
        let spec = MinimapSpec {
            cols: 1,
            rows: 20,
            cell: CellSize::new(16, 32),
            total_lines: 100,
            viewport_top: 40.0,
            viewport_lines: 25.0,
            cursor_line: Some(52),
            palette: MinimapPalette::dark_default(),
        };
        let img = render_minimap(&marks, &spec);
        assert_eq!(img.width, 16);
        assert_eq!(img.height, 640);
        assert!(img.pixels.iter().any(|&b| b > 0));
        assert_eq!(line_for_pixel_y(0, 640, 100), 1);
        assert_eq!(line_for_pixel_y(320, 640, 100), 51);
        assert_eq!(line_for_pixel_y(639, 640, 100), 100);
    }

    #[test]
    fn kitty_protocol_placeholders_and_chunking() {
        let ph = kitty::placeholder(0, 0).unwrap();
        assert_eq!(ph.chars().count(), 3);
        assert_eq!(ph.chars().next(), Some(kitty::PLACEHOLDER));
        assert!(kitty::placeholder(kitty::MAX_INDEX, kitty::MAX_INDEX).is_some());
        assert!(kitty::placeholder(kitty::MAX_INDEX + 1, 0).is_none());

        assert_eq!(kitty::id_to_hex(0x00123456), "#123456");
        assert_eq!(kitty::base64_encode(b"hello"), "aGVsbG8=");

        let big = vec![42u8; 6000];
        let chunks = kitty::transmit_virtual(&kitty::TransmitOptions::direct(
            7, 10, 10, 1, 1, &big, false,
        ));
        assert!(chunks.len() >= 2);
        assert!(chunks[0].contains("a=T,U=1,f=32,i=7,s=10,v=10,c=1,r=1,q=2,m=1;"));
        assert!(chunks.last().unwrap().starts_with("\x1b_Gm=0,q=2;"));

        let resp = kitty::parse_response("\x1b_Gi=31;OK\x1b\\").unwrap();
        assert_eq!(resp.id, Some(31));
        assert!(resp.ok);
        assert!(kitty::is_da1("\x1b[?62;22c"));
        assert!(!kitty::is_da1("\x1b_Gi=31;OK\x1b\\"));

        let wrapped = kitty::wrap_tmux_passthrough("\x1b_Ga=d\x1b\\");
        assert_eq!(wrapped, "\x1bPtmux;\x1b\x1b_Ga=d\x1b\x1b\\\x1b\\");
    }

    #[test]
    fn zlib_compresses_rgba_heavily_and_png_has_valid_signature() {
        let spec = RenderSpec::new(4, 20, CellSize::new(16, 32), RibbonPalette::dark_default());
        let ribbons = vec![Ribbon {
            kind: HunkKind::Change,
            chunk: 1,
            active: true,
            lt: 2.0,
            lb: 5.0,
            rt: 4.0,
            rb: 9.0,
            is_move: false,
            alpha: 1.0,
            custom_fill: None,
        }];
        let img = render_ribbons(&ribbons, &spec);
        let compressed = zlib::compress_zlib(&img.pixels);
        assert!(
            compressed.len() * 10 < img.pixels.len(),
            "expected >10x zlib compression on RGBA ribbon ({} -> {})",
            img.pixels.len(),
            compressed.len()
        );
        let png = zlib::encode_png(&img);
        assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
    }
}
