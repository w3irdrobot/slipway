//! The small AppIcon variant omits the buoy and only changes the tile color.
use gpui_kit::{DevicePixels, RenderImage, SvgRenderer, SvgSize, size};
use std::sync::Arc;

const APP_ICON: &str = include_str!("../../../assets/slipway.svg");

pub fn small<const N: usize>(color: &str, sizes: [i32; N]) -> [Arc<RenderImage>; N] {
    let style = format!("<style>#tile {{ fill: {color} }} #buoy {{ display: none }}</style>");
    let svg = APP_ICON.replace("<!-- small-icon-style -->", &style);
    let renderer = SvgRenderer::new(Arc::new(gpui_kit::assets::Assets));
    let mark = renderer
        .parse_svg(svg.as_bytes())
        .expect("embedded Slipway SVG");
    sizes.map(|edge| {
        let side = DevicePixels(edge);
        renderer
            .render_parsed(&mark, SvgSize::ExactSize(size(side, side)))
            .expect("rasterize Slipway mark")
    })
}
