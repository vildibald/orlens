//! App logo adapted from the Freelens icon.

use std::sync::{Arc, LazyLock};

use gpui_kit::*;

const LOGO_SVG: &[u8] = include_bytes!("../../assets/icons/orlens.svg");

static LOGO: LazyLock<Arc<Image>> =
    LazyLock::new(|| Arc::new(Image::from_bytes(ImageFormat::Svg, LOGO_SVG.to_vec())));

pub fn render() -> Img {
    img(LOGO.clone())
}
